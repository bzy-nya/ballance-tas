//! Contact detection, impact resolution, persistent friction, and normal pressure response.
use super::collision::{CollisionMesh, HullTriangleFilter};
use super::math::*;
use super::*;
use crate::Result;
use crate::numerics::add_single;
use std::collections::{BTreeMap, BTreeSet};

const CONTACT_RANGE: f64 = 0.045;

pub(super) struct ContactScanCtx<'a> {
    pub(super) caches: &'a mut QueryCaches,
    pub(super) scheduled: Option<ContactKey>,
    pub(super) prepared: &'a [(ContactKey, friction::ContactGeometry)],
    pub(super) out: &'a mut Vec<Contact>,
}

// Sphere contact refreshes only need registered triangle meshes that
// already have a contact. Keep all other fixed shapes in the prefix.
pub(super) struct FixedColliders {
    bounds: Vec<(u32, Aabb)>,
    mesh_start: usize,
}

impl FixedColliders {
    fn new(bodies: &BodyMap) -> Self {
        let mut bounds = Vec::new();
        let mut mesh_start = 0;
        for body in bodies.values() {
            if let Some(aabb) = body.fixed_contact_bounds {
                let i = bounds.len();
                bounds.push((body.id, aabb));
                if !matches!(body.shape, Shape::TriangleMesh(_)) {
                    bounds.swap(i, mesh_start);
                    mesh_start += 1;
                }
            }
        }
        Self { bounds, mesh_start }
    }
}

// Both runs are in ContactKey order. Keep the left run first on ties
// because ContactMap retains the last row for each key. Moving the full
// friction state through an insertion sort is costly for interleaved runs.
fn merge_contact_runs(rows: &mut Vec<Contact>, mid: usize, merged: &mut Vec<Contact>) {
    debug_assert!(merged.is_empty());
    if mid == 0 || mid == rows.len() || rows[mid - 1].key <= rows[mid].key {
        return;
    }
    let (left, right) = rows.split_at(mid);
    debug_assert!(left.is_sorted_by_key(|row| row.key));
    debug_assert!(right.is_sorted_by_key(|row| row.key));
    merged.reserve(rows.len());
    let mut i = 0;
    let mut j = 0;
    while i < left.len() && j < right.len() {
        if left[i].key <= right[j].key {
            merged.push(left[i].clone());
            i += 1;
        } else {
            merged.push(right[j].clone());
            j += 1;
        }
    }
    merged.extend_from_slice(&left[i..]);
    merged.extend_from_slice(&right[j..]);
    std::mem::swap(rows, merged);
    merged.clear();
}

#[test]
fn merging_contact_runs_preserves_duplicate_priority_and_reuses_scratch() {
    let mut scratch = Vec::new();
    for (features, mid) in [
        (&[1, 3, 3, 6, 0, 3, 4, 6][..], 4),
        (&[4, 5, 1, 2], 2),
        (&[1, 2, 2, 3], 2),
        (&[1, 2], 0),
        (&[1, 2], 2),
        (&[], 0),
    ] {
        let mut rows: Vec<_> = features
            .iter()
            .enumerate()
            .map(|(i, &feature)| {
                let key = ContactKey {
                    a: 1,
                    b: 2,
                    feature,
                    region: ContactRegion::Face,
                };
                Contact::from_driver(key, [0.; 3], [0., 1., 0.], i as f64)
            })
            .collect();
        let signature = |row: &Contact| (row.key, row.first_seen);
        let mut expected: Vec<_> = rows.iter().map(signature).collect();
        expected.sort_by_key(|r| r.0);
        merge_contact_runs(&mut rows, mid, &mut scratch);
        assert!(rows.iter().map(signature).eq(expected));
        assert!(scratch.is_empty());
    }
}

#[derive(Clone, Copy)]
pub(super) enum BodyFilter<'a> {
    Island(&'a FastSet<u32>, &'a [(u64, u32, u32)]),
    Scope(&'a BTreeSet<u32>),
}

impl BodyFilter<'_> {
    #[inline]
    fn contains(&self, id: &u32) -> bool {
        match self {
            Self::Island(set, _) => set.contains(id),
            Self::Scope(set) => set.contains(id),
        }
    }

    #[inline]
    fn for_each(&self, mut f: impl FnMut(u32)) {
        match self {
            Self::Island(set, _) => {
                for &id in *set {
                    f(id);
                }
            }
            Self::Scope(set) => {
                for &id in *set {
                    f(id);
                }
            }
        }
    }
}

impl PhysicsWorld {
    /// One partner per managed contact, in the same order as the public rows.
    pub fn contact_partners(&self, id: u32) -> &[u32] {
        let neighbors = self.contact_partners.get_or_init(|| {
            let mut neighbors = FastMap::<u32, Vec<u32>>::default();
            for key in self.contacts.keys() {
                neighbors.entry(key.a).or_default().push(key.b);
                neighbors.entry(key.b).or_default().push(key.a);
            }
            neighbors
        });
        neighbors.get(&id).map_or(&[], Vec::as_slice)
    }
    pub(super) fn impact_island_into(
        &self,
        key: ContactKey,
        bodies: &mut FastSet<u32>,
        pending: &mut Vec<u32>,
    ) {
        bodies.clear();
        pending.clear();
        for id in [key.a, key.b] {
            if !self.bodies[&id].fixed {
                if bodies.insert(id) {
                    pending.push(id);
                }
            }
        }
        let spans = self.contacts.pair_spans();
        while let Some(id) = pending.pop() {
            for &(packed, _, _) in spans {
                let (a, b) = ContactMap::unpack_pair(packed);
                let other = if a == id {
                    b
                } else if b == id {
                    a
                } else {
                    continue;
                };
                if !self.bodies[&other].fixed && bodies.insert(other) {
                    pending.push(other);
                }
            }
        }
    }
    // ContactMap stays unchanged between overlap detection and assembly of
    // the impact system. Retain its row ranges for both passes.
    fn collect_island_spans(&self, ids: &FastSet<u32>, spans: &mut Vec<(u64, u32, u32)>) {
        spans.clear();
        spans.extend(
            self.contacts
                .pair_spans()
                .iter()
                .copied()
                .filter(|&(packed, _, _)| {
                    let (a, b) = ContactMap::unpack_pair(packed);
                    ids.contains(&a) || ids.contains(&b)
                }),
        );
    }

    /// A core that wakes beside another movable core can acquire a contact
    /// before either receives gravity (Physics_RT 0x1001d4d0). A queued
    /// impact would run after the first integration and count the linked
    /// bodies as independent units during the movement check.
    pub(super) fn establish_waking_contacts(&mut self, waking: &[u32]) {
        if waking.len() < 2 {
            return;
        }
        let mut rows = Vec::new();
        let mut additions = Vec::new();
        let mut links = Vec::new();
        let mut neighbors = Vec::new();
        self.with_query_caches(|world, caches| {
            for (index, &id) in waking.iter().enumerate() {
                let sphere = matches!(world.bodies[&id].shape, Shape::Sphere(_));
                neighbors.clear();
                for other in world.broadphase.neighbors(id) {
                    let Some(rank) = waking.iter().position(|&a| a == other) else {
                        continue;
                    };
                    // Sphere synapses already exist when the first core wakes.
                    // Their list prepends each new neighbor. Other hulls join
                    // the unit of the neighbor that was revived first.
                    if sphere && matches!(world.bodies[&other].shape, Shape::Sphere(_)) {
                        if rank > index {
                            neighbors.push((true, !rank, other));
                        }
                    } else if rank < index {
                        neighbors.push((false, rank, other));
                    }
                }
                neighbors.sort_unstable();
                let mut joined = false;
                for &(sphere_pair, _, other) in &neighbors {
                    // The revival walk skips a neighbor with friction info
                    // (0x1001d54d). Do not add a third row around a cycle.
                    if sphere_pair && (links.iter().any(|&(x, y)| x == other || y == other)
                        || !world.contact_partners(other).is_empty())
                    {
                        continue;
                    }
                    let pair = (id.min(other), id.max(other));
                    let a = &world.bodies[&pair.0];
                    let b = &world.bodies[&pair.1];
                    if (!a.group.is_empty() && a.group == b.group)
                        || !world.contacts.pair_slice(pair).0.is_empty()
                        || !a.bounds().expanded(CONTACT_RANGE).overlaps(b.bounds())
                    {
                        continue;
                    }
                    // A terminal convex hull owns one distance query. Nearby
                    // triangles from the same surface must not add extra rows.
                    let face = match (&a.shape, &b.shape) {
                        (Shape::Sphere(_), Shape::Convex(mesh)) => {
                            let Some((h, _)) = world.sphere_hull_feature(a, b, mesh) else {
                                continue;
                            };
                            (h.edge / 3) as u64
                        }
                        (Shape::Convex(mesh), Shape::Sphere(_)) => {
                            let Some((h, _)) = world.sphere_hull_feature(b, a, mesh) else {
                                continue;
                            };
                            (h.edge / 3) as u64
                        }
                        (Shape::Convex(_), Shape::Convex(_)) | (Shape::Sphere(_), Shape::Sphere(_)) => 0,
                        _ => continue,
                    };
                    rows.clear();
                    let mut scan = ContactScanCtx {
                        caches,
                        scheduled: None,
                        prepared: &[],
                        out: &mut rows,
                    };
                    world.append_leaf_contacts(&mut scan, (a, &a.shape), (b, &b.shape), 0);
                    let Some(mut row) = rows.drain(..).find(|row| {
                        row.key.feature == face && row.friction.is_some() && row.penetration >= 0.
                    }) else {
                        continue;
                    };
                    friction::initialize(a, b, &mut row);
                    // Join the first neighbor's unit, then append any
                    // further neighbors to the unit that just survived.
                    links.push(if joined || sphere_pair { (other, id) } else { (id, other) });
                    joined = true;
                    additions.push(row);
                }
            }
        });
        if additions.is_empty() {
            return;
        }
        self.transfer_friction_rows(&additions);
        self.merge_ordered_units(links.into_iter());
        self.broadphase.order_waking_hulls(&self.bodies, waking);
        // All rows share a timestamp. Record the actual creation order
        // before the contact map sorts them by body ID. Pressure rows
        // prepend to the list, while friction pairs append to the vector.
        for row in additions {
            let pair = (row.key.a, row.key.b);
            if !self.friction_pairs.contains(&pair) {
                self.friction_pairs.push(pair);
                let first = row.friction.as_ref().unwrap().body_id();
                self.friction_energy.insert(pair, friction::PairEnergy::new(first));
            }
            if !self.friction_order.contains(&row.key) {
                self.friction_order.insert(0, row.key);
                self.friction_order_dirty = true;
            }
            self.contacts.insert(row.key, row);
        }
        self.unit_components.take();
        self.contact_partners.take();
        self.friction_systems.take();
        self.refresh_friction_membership();
    }

    pub(super) fn detect_contacts(
        &mut self,
        scheduled: Option<ContactKey>,
        affected: Option<BodyFilter<'_>>,
        prepared: &[(ContactKey, friction::ContactGeometry)],
    ) -> Vec<Contact> {
        #[cfg(feature = "physics-profile")]
        let _span = profiling::span(profiling::Component::ContactDetection);
        // Pre-cache publication_basis once per participating body so repeated
        // bounds / mesh / convex queries do not recompute rotation::matrix.
        if let Some(trigger) = scheduled {
            if let Some(ids) = affected {
                ids.for_each(|id| {
                    self.bodies.get_mut(&id).unwrap().ensure_publication_basis();
                });
            } else {
                self.bodies.for_each_movable_mut(|body| {
                    if !body.sleeping {
                        body.ensure_publication_basis();
                    }
                });
            }
            self.bodies
                .get_mut(&trigger.a)
                .unwrap()
                .ensure_publication_basis();
            self.bodies
                .get_mut(&trigger.b)
                .unwrap()
                .ensure_publication_basis();
        } else {
            self.bodies.for_each_movable_mut(|body| {
                if !body.sleeping && affected.is_none_or(|ids| ids.contains(&body.id)) {
                    body.ensure_publication_basis();
                }
            });
        }
        let mut contacts = std::mem::take(&mut self.contact_rows);
        let pair_ids = &mut self.contact_response_scratch.detect_pairs;
        let movable_entries = &mut self.contact_response_scratch.detect_movable;
        pair_ids.clear();
        movable_entries.clear();
        if let Some(trigger) = scheduled {
            // The map already groups each pair once in key order. Preserve
            // that order when inserting the pair that triggered the impact.
            let (spans, filter) = match affected {
                Some(BodyFilter::Island(_, spans)) => (spans, None),
                _ => (self.contacts.pair_spans(), affected),
            };
            let mut reversed = false;
            for &(packed, _, _) in spans {
                let (a, b) = ContactMap::unpack_pair(packed);
                if filter.is_some_and(|ids| !ids.contains(&a) && !ids.contains(&b)) {
                    continue;
                }
                reversed |= a > b;
                pair_ids.push((a.min(b), a.max(b)));
            }
            if reversed {
                pair_ids.sort_unstable();
                pair_ids.dedup();
            }
            let pair = (trigger.a.min(trigger.b), trigger.a.max(trigger.b));
            if affected.is_none_or(|ids| ids.contains(&trigger.a) || ids.contains(&trigger.b))
                && let Err(i) = pair_ids.binary_search(&pair)
            {
                pair_ids.insert(i, pair);
            }
        }
        let mut bounds_for = |body: &Body| {
            if let Some(bounds) = body.fixed_contact_bounds {
                return bounds;
            }
            let pose = bounds_pose(body);
            let cached = self
                .bounds_cache
                .entry(body.id)
                .or_insert_with(|| (pose, body.bounds()));
            if cached.0 != pose {
                *cached = (pose, body.bounds());
            }
            cached.1
        };
        if scheduled.is_some() {
            pair_ids.retain(|&(aid, bid)| {
                let a = &self.bodies[&aid];
                let b = &self.bodies[&bid];
                a.collision_enabled
                    && b.collision_enabled
                    && (!(a.fixed || a.sleeping) || !(b.fixed || b.sleeping))
                    && (a.group.is_empty() || a.group != b.group)
                    && bounds_for(a)
                        .expanded(CONTACT_RANGE)
                        .overlaps(bounds_for(b))
            });
        } else {
            let fixed = self
                .collider_bounds
                .get_or_init(|| Arc::new(FixedColliders::new(&self.bodies)));
            let movable_slots = self.bodies.movable_slots();
            let mut moving = movable_slots
                .iter()
                .map(|&slot| self.bodies.by_slot(slot))
                .filter(|b| b.collision_enabled && !b.sleeping);
            let Some(one) = moving.next() else {
                return contacts;
            };
            if moving.next().is_none() {
                let spans = self.contacts.pair_spans();
                let refresh_meshes = matches!(one.shape, Shape::Sphere(_))
                    && spans.len() < fixed.bounds.len() - fixed.mesh_start;
                if refresh_meshes
                    && spans.is_empty()
                    && fixed.mesh_start == 0
                    && movable_slots.len() == 1
                {
                    return contacts;
                }
                let bounds = bounds_for(one);
                let expanded = bounds.expanded(CONTACT_RANGE);
                let mut include = |id, other_bounds: Aabb| {
                    let overlaps = if one.id < id {
                        expanded.overlaps(other_bounds)
                    } else {
                        other_bounds.expanded(CONTACT_RANGE).overlaps(bounds)
                    };
                    if !overlaps {
                        return;
                    }
                    let other = &self.bodies[&id];
                    if !other.collision_enabled
                        || (!one.group.is_empty() && one.group == other.group)
                        || affected.is_some_and(|set| !set.contains(&one.id) && !set.contains(&id))
                    {
                        return;
                    }
                    pair_ids.push(if one.id < id {
                        (one.id, id)
                    } else {
                        (id, one.id)
                    });
                };
                let mut fixed_bounds = fixed.bounds.as_slice();
                if refresh_meshes {
                    // mesh_contacts cannot create a sphere/mesh row outside a
                    // scheduled impact. Keep the same bounds and group tests
                    // for the existing pairs, including each mesh only once.
                    fixed_bounds = &fixed_bounds[..fixed.mesh_start];
                    for &(packed, _, _) in spans {
                        let (a, b) = ContactMap::unpack_pair(packed);
                        if a > b || (a != one.id && b != one.id) {
                            continue;
                        }
                        let id = if a == one.id { b } else { a };
                        let other = &self.bodies[&id];
                        if let Some(bounds) = other.fixed_contact_bounds
                            && matches!(other.shape, Shape::TriangleMesh(_))
                        {
                            include(id, bounds);
                        }
                    }
                }
                for &(id, bounds) in fixed_bounds {
                    include(id, bounds);
                }
                for &slot in movable_slots {
                    let other = self.bodies.by_slot(slot);
                    if other.id != one.id && other.collision_enabled {
                        include(other.id, bounds_for(other));
                    }
                }
                if pair_ids.len() > 1 {
                    pair_ids.sort_unstable();
                }
            } else {
                // Only movable bodies need fresh bounds; fixed colliders stay in `collider_bounds`.
                for &slot in movable_slots {
                    let body = self.bodies.by_slot(slot);
                    if body.collision_enabled {
                        movable_entries.push((body.id, bounds_for(body), !body.sleeping));
                    }
                }
                for (mi, &(aid, a_bounds, a_awake)) in movable_entries.iter().enumerate() {
                    if !a_awake {
                        continue;
                    }
                    let a = &self.bodies[&aid];
                    let a_expanded = a_bounds.expanded(CONTACT_RANGE);
                    for &(fid, f_bounds) in &fixed.bounds {
                        let overlaps = if aid < fid {
                            a_expanded.overlaps(f_bounds)
                        } else {
                            f_bounds.expanded(CONTACT_RANGE).overlaps(a_bounds)
                        };
                        if !overlaps {
                            continue;
                        }
                        let other = &self.bodies[&fid];
                        if !other.collision_enabled
                            || (!a.group.is_empty() && a.group == other.group)
                            || affected.is_some_and(|set| !set.contains(&aid) && !set.contains(&fid))
                        {
                            continue;
                        }
                        pair_ids.push(if aid < fid { (aid, fid) } else { (fid, aid) });
                    }
                    for (mj, &(bid, b_bounds, b_awake)) in movable_entries.iter().enumerate() {
                        if mj == mi || (b_awake && mj < mi) {
                            continue;
                        }
                        let overlaps = if aid < bid {
                            a_expanded.overlaps(b_bounds)
                        } else {
                            b_bounds.expanded(CONTACT_RANGE).overlaps(a_bounds)
                        };
                        if !overlaps {
                            continue;
                        }
                        let b = &self.bodies[&bid];
                        if (!a.group.is_empty() && a.group == b.group)
                            || affected.is_some_and(|set| !set.contains(&aid) && !set.contains(&bid))
                        {
                            continue;
                        }
                        pair_ids.push(if aid < bid { (aid, bid) } else { (bid, aid) });
                    }
                }
                if pair_ids.len() > 1 {
                    pair_ids.sort_unstable();
                }
            }
        }
        if pair_ids.is_empty() {
            return contacts;
        }
        let mut pair_ids = std::mem::take(pair_ids);
        let early_return = self.with_query_caches(|world, caches| {
            let mut aa = Vec::new();
            let mut bb = Vec::new();
            let mut solve_pair = |(aid, bid): (u32, u32), out: &mut Vec<Contact>| {
                let a = &world.bodies[&aid];
                let b = &world.bodies[&bid];
                match (&a.shape, &b.shape) {
                    (Shape::Compound(_), _) | (_, Shape::Compound(_)) => {
                        aa.clear();
                        bb.clear();
                        a.shape.leaves(&mut aa);
                        b.shape.leaves(&mut bb);
                        let stride = aa
                            .iter()
                            .chain(&bb)
                            .map(|s| match s {
                                Shape::Convex(m) | Shape::TriangleMesh(m) => {
                                    m.triangle_count() as u64 + 1
                                }
                                _ => 1,
                            })
                            .max()
                            .unwrap_or(1);
                        // Compound bounds include the empty space between leaves.
                        // Keep the original indices for contact keys and ordering.
                        let time = world.clock.time_seconds;
                        let mut poses = None;
                        for (i, sa) in aa.iter().enumerate() {
                            let mut a_bounds = None;
                            for (j, sb) in bb.iter().enumerate() {
                                let offset = (i * bb.len() + j) as u64 * stride;
                                if let (Shape::Convex(ma), Shape::Convex(mb)) = (sa, sb) {
                                    let (pa, pb) = *poses.get_or_insert_with(|| {
                                        (a.query_pose(time, false), b.query_pose(time, false))
                                    });
                                    // Allow an extra contact shell for the single-precision
                                    // feature tests, as in HullTriangleFilter.
                                    let bounds = a_bounds.get_or_insert_with(|| {
                                        ma.bounds.transformed(pa).expanded(2. * CONTACT_RANGE)
                                    });
                                    if !bounds.overlaps(mb.bounds.transformed(pb)) {
                                        continue;
                                    }
                                    let pair =
                                        polyhedron::LedgePair::from_leaves([a.id, b.id], [sa, sb]);
                                    let mut scan = ContactScanCtx {
                                        caches,
                                        scheduled,
                                        prepared,
                                        out,
                                    };
                                    world.convex_pair_contacts(
                                        &mut scan,
                                        (a, ma),
                                        (b, mb),
                                        pair,
                                        offset,
                                        scheduled.map(|key| (key.a, key.b)),
                                    );
                                    continue;
                                }
                                let mut scan = ContactScanCtx {
                                    caches,
                                    scheduled,
                                    prepared,
                                    out,
                                };
                                world.append_leaf_contacts(&mut scan, (a, sa), (b, sb), offset);
                            }
                        }
                    }
                    _ => {
                        let mut scan = ContactScanCtx {
                            caches,
                            scheduled,
                            prepared,
                            out,
                        };
                        world.append_leaf_contacts(&mut scan, (a, &a.shape), (b, &b.shape), 0);
                    }
                }
            };
            let mut early = false;
            if let Some(trigger) = scheduled
                && let Ok(index) = pair_ids.binary_search(&(trigger.a, trigger.b))
            {
                solve_pair(pair_ids.remove(index), &mut contacts);
                // An out-of-range trigger cannot build an impact system.
                // Other pairs only contribute after this precise recheck.
                let first = contacts
                    .iter()
                    .filter(|row| row.key.feature == trigger.feature)
                    .min_by_key(|row| row.key);
                if first
                    .is_none_or(|row| -row.penetration >= f64::from(0.01_f32 + 0.01_f32 * 0.1_f32))
                {
                    if contacts.len() > 1 {
                        contacts.sort_by_key(|row| row.key);
                    }
                    early = true;
                }
            }
            if !early {
                for &pair in &pair_ids {
                    solve_pair(pair, &mut contacts);
                }
            }
            early
        });
        self.contact_response_scratch.detect_pairs = pair_ids;
        if early_return {
            return contacts;
        }
        contacts.retain(|c| {
            c.penetration >= -COLLISION_DISTANCE - 1e-8
                || scheduled.is_some_and(|k| {
                    k.a == c.key.a
                        && k.b == c.key.b
                        && (k.feature == c.key.feature || c.exact_convex_order.is_some())
                })
                || self.contacts.contains_key(&c.key)
        });
        if contacts.len() > 1 {
            contacts.sort_by_key(|c| c.key);
        }
        contacts
    }
    pub(super) fn contact(
        &self,
        a: &Body,
        b: &Body,
        feature: u64,
        point: V,
        normal: V,
        penetration: f64,
    ) -> Contact {
        let key = ContactKey {
            a: a.id,
            b: b.id,
            feature,
            region: ContactRegion::Face,
        };
        self.contact_with_key(a, b, key, point, normal, penetration)
    }
    pub(super) fn contact_with_key(
        &self,
        a: &Body,
        b: &Body,
        key: ContactKey,
        point: V,
        normal: V,
        penetration: f64,
    ) -> Contact {
        self.contact_with_key_existing(
            [a, b],
            key,
            point,
            normal,
            penetration,
            self.contacts.get(&key),
        )
    }

    #[inline]
    fn contact_with_key_existing(
        &self,
        [a, b]: [&Body; 2],
        key: ContactKey,
        point: V,
        normal: V,
        penetration: f64,
        existing: Option<&Contact>,
    ) -> Contact {
        let speed = if a.fixed {
            if b.fixed {
                0.0
            } else {
                dot(sub([0.0; 3], b.speed_at(point)), normal)
            }
        } else if b.fixed {
            dot(a.speed_at(point), normal)
        } else {
            dot(sub(a.speed_at(point), b.speed_at(point)), normal)
        };
        let target_velocity = if speed < -1.0 {
            let restitution =
                (f64::from(a.material.elasticity) * f64::from(b.material.elasticity)).sqrt();
            -speed * restitution
        } else {
            0.0
        };
        Contact {
            key,
            point,
            normal,
            penetration,
            normal_impulse: 0.0,
            friction_impulse: [0.0; 3],
            first_seen: existing.map_or(self.clock.time_seconds, |c| c.first_seen),
            last_seen: self.clock.time_seconds,
            friction: existing.and_then(|c| c.friction.clone()),
            exact_convex_order: None,
            target_velocity,
        }
    }

    pub(super) fn convex_mesh_contacts(
        &self,
        scan: &mut ContactScanCtx<'_>,
        (a, hull): (&Body, &CollisionMesh),
        (b, mb): (&Body, &CollisionMesh),
        feature_offset: u64,
    ) {
        let ContactScanCtx {
            caches,
            scheduled,
            prepared,
            out,
        } = scan;
        let scheduled = *scheduled;
        let prepared = *prepared;
        let bounds = if !matches!(a.shape, Shape::Compound(_))
            && let Some((_, cached)) = self.bounds_cache.get(&a.id)
        {
            *cached
        } else {
            a.mesh_bounds(hull)
        }
        .expanded(0.02);
        let r = b.orientation_basis();
        let origin = b.origin();
        let centered = Aabb {
            min: sub(bounds.min, origin),
            max: sub(bounds.max, origin),
        };
        let query = centered.projected(std::array::from_fn(|i| r.map(|row| row[i])));
        let ctx = self.query_context();
        let pair_ab = (a.id.min(b.id), a.id.max(b.id));
        let (pair_keys, pair_vals) = self.contacts.pair_slice(pair_ab);
        let pair_prepared = if prepared.is_empty() {
            &[][..]
        } else {
            let start = prepared.partition_point(|g| (g.0.a, g.0.b) < pair_ab);
            let mut end = start;
            while end < prepared.len() && (prepared[end].0.a, prepared[end].0.b) == pair_ab {
                end += 1;
            }
            &prepared[start..end]
        };
        let mut filter = None;
        mb.query_each(query, &mut |triangle| {
            // This overlap scan precedes the PSI commit. An unused candidate
            // must not publish its old interpolated pose or feature handles.
            let (filter, poses) = filter.get_or_insert_with(|| {
                let poses = [a, b].map(|body| body.query_pose(ctx.time_seconds, false));
                let filter =
                    HullTriangleFilter::new(hull.bounds, poses[0], poses[1], CONTACT_RANGE);
                (filter, poses)
            });
            let mut closest = || {
                polyhedron::closest(
                    ctx,
                    caches,
                    mindist::SurfacePair {
                        a,
                        hull,
                        b,
                        surface: mb,
                    },
                    triangle,
                    poses,
                )
            };
            if filter.separates(triangle) {
                debug_assert!(closest().is_none_or(|(q, _)| q.distance > CONTACT_RANGE));
                return;
            }
            let Some((query, [ha, hb])) = closest() else {
                return;
            };
            if query.distance <= CONTACT_RANGE {
                let key = ContactKey {
                    a: pair_ab.0,
                    b: pair_ab.1,
                    feature: u64::from(triangle.feature) + feature_offset,
                    region: ContactRegion::Polyhedron {
                        a: ha.hull_region(hull),
                        b: hb.triangle_region(triangle),
                    },
                };
                let existing = ContactMap::find_in_pair(pair_keys, pair_vals, &key);
                let triggered = scheduled
                    .is_some_and(|k| k.a == key.a && k.b == key.b && k.feature == key.feature);
                if query.distance > COLLISION_DISTANCE + 1e-8 && !triggered && existing.is_none() {
                    return;
                }
                out.push(self.poly_contact(a, b, key, query, pair_prepared, existing));
            }
        });
    }
    pub(super) fn poly_contact(
        &self,
        a: &Body,
        b: &Body,
        key: ContactKey,
        query: polyhedron::Closest,
        prepared: &[(ContactKey, friction::ContactGeometry)],
        existing: Option<&Contact>,
    ) -> Contact {
        let primary = if query.first == 0 { a } else { b };
        let retained = existing.and_then(|row| row.friction.as_ref());
        // The PSI preparation published these same object poses. Reuse its
        // anchor only if the directed features (including winding) agree.
        let cached = !prepared.is_empty()
            && retained.is_some_and(|state| state.matches_polyhedron(primary.id, &query))
            && if prepared.len() <= 8 {
                prepared.iter().any(|g| g.0 == key)
            } else {
                prepared.binary_search_by_key(&key, |g| g.0).is_ok()
            };
        let fresh =
            (!cached).then(|| friction::Friction::polyhedron(a, b, query, self.clock.time_seconds));
        let state = fresh.as_ref().or(retained).unwrap();
        let (normal, point) = state.surface_contact(primary);
        let n = normal.map(|v| f64::from(if primary.id == a.id { -v } else { v }));
        let mut contact = if a.id > b.id {
            self.contact_with_key_existing(
                [b, a],
                key,
                point,
                scale(n, -1.),
                -query.distance,
                existing,
            )
        } else {
            self.contact_with_key_existing([a, b], key, point, n, -query.distance, existing)
        };
        if contact.friction.is_none() {
            contact.friction = fresh;
        }
        contact
    }
    pub(super) fn convex_pair_contacts(
        &self,
        scan: &mut ContactScanCtx<'_>,
        (a, ma): (&Body, &CollisionMesh),
        (b, mb): (&Body, &CollisionMesh),
        pair: polyhedron::LedgePair,
        feature_offset: u64,
        admitted_pair: Option<(u32, u32)>,
    ) {
        let ContactScanCtx {
            caches,
            prepared,
            out,
            ..
        } = scan;
        let prepared = *prepared;
        // During an impact a new row needs either the trigger or an exact
        // pair admitted while growing the waking unit's friction system.
        let admitted = admitted_pair == Some((a.id, b.id));
        let (keys, values) = self.contacts.pair_slice((a.id, b.id));
        if admitted_pair.is_some() && !admitted && !keys.iter().any(|k| k.feature == feature_offset)
        {
            return;
        }
        let ctx = self.query_context();
        let Some((query, [ha, hb])) = polyhedron::closest_convex(ctx, caches, pair, a, ma, b, mb)
        else {
            return;
        };
        if query.distance > CONTACT_RANGE {
            return;
        }
        let key = ContactKey {
            a: a.id,
            b: b.id,
            feature: feature_offset,
            region: ContactRegion::Polyhedron {
                a: ha.hull_region(ma),
                b: hb.hull_region(mb),
            },
        };
        let existing = ContactMap::find_in_pair(keys, values, &key);
        if !admitted && existing.is_none() && (admitted_pair.is_some() || query.distance > 0.) {
            return;
        }
        let mut contact = self.poly_contact(a, b, key, query, prepared, existing);
        if a.sleeping != b.sleeping && !a.fixed && !b.fixed {
            contact.exact_convex_order = polyhedron::exact_convex_order(caches, pair);
        }
        out.push(contact);
    }
    pub(super) fn mesh_contacts(
        &self,
        scan: &mut ContactScanCtx<'_>,
        (sphere, radius): (&Body, f64),
        (mesh_body, mesh_shape, mesh): (&Body, &Shape, &CollisionMesh),
        reverse: bool,
        feature_offset: u64,
    ) {
        let ContactScanCtx {
            caches,
            scheduled,
            out,
            ..
        } = scan;
        let scheduled = *scheduled;
        let pair_ab = (sphere.id.min(mesh_body.id), sphere.id.max(mesh_body.id));
        let (pair_keys, pair_vals) = self.contacts.pair_slice(pair_ab);
        let is_fixed_mesh = mesh_body.fixed && matches!(mesh_body.shape, Shape::TriangleMesh(_));
        let is_convex_leaf = matches!(mesh_shape, Shape::Convex(_));
        let is_compound = matches!(mesh_body.shape, Shape::Compound(_));
        // Like a standalone hull, a convex child needs a queued impact to
        // start contact with a sphere. Overlap with a different child after
        // a bounce must not turn into another impact during a PSI refresh.
        let convex_child = is_compound && is_convex_leaf && matches!(sphere.shape, Shape::Sphere(_));
        let refresh_only =
            scheduled.is_none() && ((is_fixed_mesh && !is_convex_leaf) || convex_child);
        if refresh_only && pair_keys.is_empty() {
            return;
        }
        let matrix = mesh_body.orientation_basis();
        let origin = mesh_body.origin();
        let sphere_origin = sphere.origin();
        let center = inverse(matrix, sub(sphere_origin, origin));
        let max_dist = radius + CONTACT_RANGE;
        let max_dist_sq_guard = (max_dist + 1e-12) * (max_dist + 1e-12);
        if is_fixed_mesh && !is_convex_leaf {
            let mut query_tracked = None;
            let bounds = Aabb::point(center).expanded(max_dist);
            let mut visit = |triangle: &collision::Triangle| {
                let feat = u64::from(triangle.feature) + feature_offset;
                let (q, region) = triangle.closest_feature(center);
                let d = sub(center, q);
                let dist_sq = dot(d, d);
                if dist_sq > max_dist_sq_guard {
                    return;
                }
                let distance = dist_sq.sqrt();
                if distance > max_dist {
                    return;
                }
                let key = ContactKey {
                    a: pair_ab.0,
                    b: pair_ab.1,
                    feature: feat,
                    region: region.into(),
                };
                let existing = if pair_keys.is_empty() {
                    None
                } else {
                    ContactMap::find_in_pair(pair_keys, pair_vals, &key)
                };
                // The closest region can change on an existing triangle.
                if refresh_only && existing.is_none() {
                    return;
                }
                let normal = transform(
                    matrix,
                    if distance > 1e-12 {
                        scale(d, 1.0 / distance)
                    } else {
                        triangle.normal()
                    },
                );
                let point = sub(
                    sphere_origin,
                    scale(normal.map(|v| f64::from(v as f32)), radius),
                );
                let mut contact = if reverse {
                    self.contact_with_key_existing(
                        [mesh_body, sphere],
                        key,
                        point,
                        scale(normal, -1.0),
                        radius - distance,
                        existing,
                    )
                } else {
                    self.contact_with_key_existing(
                        [sphere, mesh_body],
                        key,
                        point,
                        normal,
                        radius - distance,
                        existing,
                    )
                };
                if contact.friction.is_none() {
                    let tracked = *query_tracked.get_or_insert_with(|| {
                        self.sphere_queries
                            .get(&(sphere.id, mesh_body.id))
                            .map(|q| &q.tracked)
                    });
                    let hint = tracked
                        .and_then(|map| map.get(&triangle.feature))
                        .map(|p| p.feature);
                    contact.friction = Some(friction::Friction::triangle(
                        triangle,
                        mesh_body,
                        sphere,
                        normal,
                        self.clock.time_seconds,
                        hint,
                    ));
                }
                out.push(contact);
            };
            if refresh_only {
                // Rows for different regions of one triangle share a query.
                for group in pair_keys.chunk_by(|a, b| a.feature == b.feature) {
                    if let Some(feature) = group[0].feature.checked_sub(feature_offset)
                        && let Ok(feature) = u32::try_from(feature)
                    {
                        mesh.query_feature(bounds, feature, &mut visit);
                    }
                }
            } else {
                mesh.query_each(bounds, &mut visit);
            }
            return;
        }
        let query_tracked = self
            .sphere_queries
            .get(&(sphere.id, mesh_body.id))
            .map(|q| &q.tracked);
        let leaf_feature = std::cell::OnceCell::new();
        let terminal_hull = matches!(mesh_body.shape, Shape::Convex(_));
        let ctx = self.query_context();
        let caches_cell = std::cell::RefCell::new(caches);
        let closest_leaf = || {
            *leaf_feature.get_or_init(|| {
                if terminal_hull {
                    self.sphere_hull_feature(sphere, mesh_body, mesh)
                        .map(|(handle, _)| handle)
                } else if is_convex_leaf {
                    polyhedron::sphere_convex(
                        ctx,
                        *caches_cell.borrow_mut(),
                        sphere,
                        mesh_body,
                        mesh,
                        false,
                    )
                } else {
                    None
                }
            })
        };
        let compound_info = std::cell::OnceCell::new();
        let get_compound_info = || {
            if !is_convex_leaf || !is_compound {
                return (None, None, None);
            }
            *compound_info.get_or_init(|| {
                caches_cell
                    .borrow()
                    .sphere_compounds
                    .get(&(sphere.id, mesh_body.id))
                    .map_or((None, None, None), |query| {
                        // The waking core walks its exact synapses, including
                        // other child ledges of the same compound (0x1001d4d0).
                        let exact_contact = (sphere.sleeping || mesh_body.sleeping)
                            .then(|| {
                                query.exact_contact(
                                    sphere,
                                    mesh_body,
                                    mesh,
                                    self.clock.time_seconds,
                                )
                            })
                            .flatten();
                        (query.edge(mesh), query.exact_face(mesh), exact_contact)
                    })
            })
        };
        let trigger = scheduled.filter(|key| {
            (key.a, key.b) == pair_ab
                && (feature_offset..feature_offset + mesh.triangle_count() as u64)
                    .contains(&key.feature)
        });
        mesh.query_each(
            Aabb::point(center).expanded(max_dist),
            &mut |triangle| {
                let (q, region) = triangle.closest_feature(center);
                let d = sub(center, q);
                let dist_sq = dot(d, d);
                if dist_sq > max_dist_sq_guard {
                    return;
                }
                let distance = dist_sq.sqrt();
                if distance > max_dist {
                    return;
                }
                let key = ContactKey {
                    a: pair_ab.0,
                    b: pair_ab.1,
                    feature: u64::from(triangle.feature) + feature_offset,
                    region: region.into(),
                };
                let existing = ContactMap::find_in_pair(pair_keys, pair_vals, &key);
                if existing.is_none()
                    && (refresh_only || (scheduled.is_none() && is_fixed_mesh && distance > radius))
                {
                    return;
                }
                let (directed_edge, compound_face, exact_contact) = get_compound_info();
                let normal = transform(
                    matrix,
                    if distance > 1e-12 {
                        scale(d, 1.0 / distance)
                    } else {
                        triangle.normal()
                    },
                );
                // Contact response uses the sphere surface point, retaining the
                // separation gap to the other surface rather than extending the arm.
                let point = sub(
                    sphere_origin,
                    scale(normal.map(|v| f64::from(v as f32)), radius),
                );
                let mut contact = if reverse {
                    self.contact_with_key_existing(
                        [mesh_body, sphere],
                        key,
                        point,
                        scale(normal, -1.0),
                        radius - distance,
                        existing,
                    )
                } else {
                    self.contact_with_key_existing(
                        [sphere, mesh_body],
                        key,
                        point,
                        normal,
                        radius - distance,
                        existing,
                    )
                };
                if let Some((handle, order)) = exact_contact {
                    // Growth and impact reuse the same mindist for the trigger
                    // ledge (ivp_impact.cxx, 0x10023d43). Its adjacent triangles
                    // must not create a second row during the wake-up.
                    let matches_ledge = trigger.map_or_else(
                        || {
                            handle.edge / 3 == triangle.feature as usize
                                && match region {
                                    proximity::Feature::Vertex(_) => handle.kind == 0,
                                    proximity::Feature::Edge(_) => handle.kind == 1,
                                    proximity::Feature::Face(_) => handle.kind == 2,
                                }
                        },
                        |trigger| trigger.feature == key.feature,
                    );
                    if matches_ledge {
                        contact.exact_convex_order = Some(order);
                    }
                }
                if contact.friction.is_none() {
                    let hull_edge = (terminal_hull
                        && matches!(region, proximity::Feature::Edge(_)))
                    .then(closest_leaf)
                    .flatten()
                    .filter(|handle| handle.kind == 1)
                    .map(|handle| mesh.topology().edge_vertices(handle.edge));
                    // IVP_Contact_Point copies the impact mindist's synapse edge
                    // (ivp_friction.cxx, 0x1001a8b0). PF uses that directed
                    // edge to build the friction basis (0x1001f003–0x1001f036).
                    let hull_face = || {
                        if !matches!(region, proximity::Feature::Face(_)) {
                            return None;
                        }
                        let matching_face = |h: &poly_query::Handle| {
                            h.kind == 2 && h.edge / 3 == triangle.feature as usize
                        };
                        let handle = compound_face
                            .map(|(handle, _)| handle)
                            .filter(matching_face)
                            .or_else(|| closest_leaf().filter(matching_face))?;
                        Some(proximity::Feature::Face(handle.edge % 3))
                    };
                    let hint = hull_edge
                        .and_then(|edge| region.with_edge_direction(triangle, edge))
                        .or_else(hull_face)
                        .or_else(|| {
                            query_tracked
                                .and_then(|map| map.get(&triangle.feature))
                                .map(|p| p.feature)
                        })
                        .or_else(|| {
                            directed_edge
                                .and_then(|edge| region.with_edge_direction(triangle, edge))
                        });
                    contact.friction = Some(friction::Friction::triangle(
                        triangle,
                        mesh_body,
                        sphere,
                        normal,
                        self.clock.time_seconds,
                        hint,
                    ));
                }
                out.push(contact);
            },
        );
    }
    /// Waking a connected unit walks its other exact synapses before the
    /// triggering impulse is solved. A nearby hull can therefore contribute
    /// pressure now even though its own timed impact is still in the queue.
    fn grow_unit_contact(&mut self, trigger: ContactKey, rows: &[Contact]) -> Option<(Contact, u32)> {
        let a = &self.bodies[&trigger.a];
        let b = &self.bodies[&trigger.b];
        let (moving, target) = if a.sleeping { (b, a) } else { (a, b) };
        if !matches!(moving.shape, Shape::Sphere(_) | Shape::Convex(_)) {
            return None;
        };
        if moving.fixed
            || moving.sleeping
            || target.fixed
            || !target.sleeping
            || self.contacts.values().any(|row| {
                [row.key.a, row.key.b].contains(&moving.id) && row.friction.is_some()
            })
        {
            return None;
        }
        let unit = self
            .connected_units()
            .iter()
            .find(|unit| unit.contains(&target.id) && unit.len() > 1)?;
        // IVP_Simulation_Unit (0x10011f80) revives in reverse core order.
        // Once any one core creates friction with the moving core, 0x1001d4d0
        // rejects the remaining synapses for that core. The timed impact
        // still runs on its own pair even if another core got there first.
        let order = if unit.iter().any(|id| self.bodies[id].movement.unit_rank != 0) {
            let mut order = unit.clone();
            order.sort_by_key(|id| self.bodies[id].movement.unit_rank);
            order
        } else {
            self.constraint_core_order(target.id)?
        };
        let moving_id = moving.id;
        let target_id = target.id;
        let mut candidates = Vec::new();
        for id in order.into_iter().rev() {
            if id == target_id {
                if rows.iter().any(|c| {
                    c.key.a == trigger.a && c.key.b == trigger.b
                        && (c.key == trigger || c.exact_convex_order.is_some())
                        && (-c.penetration as f32) < CONTACT_RANGE as f32
                }) {
                    return None;
                }
                continue;
            }
            let hull = &self.bodies[&id];
            let Shape::Convex(mesh) = &hull.shape else {
                continue;
            };
            if !hull.sleeping || !hull.collision_enabled {
                continue;
            }
            let moving = &self.bodies[&moving_id];
            let Shape::Sphere(radius) = &moving.shape else {
                // Only existing exact synapses participate. Query the geometry
                // at impact time, before either sleeping core is synchronized.
                let (lo, hi) = (moving_id.min(id), moving_id.max(id));
                let (left, right) = (&self.bodies[&lo], &self.bodies[&hi]);
                let pair = polyhedron::LedgePair::from_leaves([lo, hi], [&left.shape, &right.shape]);
                if polyhedron::exact_convex_order(&self.caches, pair).is_none() {
                    continue;
                }
                candidates.clear();
                self.with_query_caches(|world, caches| {
                    let (left, right) = (&world.bodies[&lo], &world.bodies[&hi]);
                    let (Shape::Convex(ma), Shape::Convex(mb)) = (&left.shape, &right.shape) else {
                        unreachable!()
                    };
                    let mut scan = ContactScanCtx {
                        caches,
                        scheduled: None,
                        prepared: &[],
                        out: &mut candidates,
                    };
                    world.convex_pair_contacts(&mut scan, (left, ma), (right, mb), pair, 0, Some((lo, hi)));
                });
                if let Some(mut row) = candidates.pop()
                    && (-row.penetration as f32) < CONTACT_RANGE as f32
                {
                    friction::initialize(&self.bodies[&lo], &self.bodies[&hi], &mut row);
                    return Some((row, id));
                }
                continue;
            };
            if !self.sphere_hull_is_exact(moving_id, id) {
                continue;
            }
            let Some((handle, _)) = self.sphere_hull_feature(moving, hull, mesh) else {
                continue;
            };
            candidates.clear();
            let mut tmp_caches = QueryCaches::default();
            let mut scan = ContactScanCtx {
                caches: &mut tmp_caches,
                scheduled: Some(trigger),
                prepared: &[],
                out: &mut candidates,
            };
            self.mesh_contacts(
                &mut scan,
                (moving, *radius),
                (hull, &hull.shape, mesh),
                moving.id > id,
                0,
            );
            if let Some(mut row) = candidates.drain(..).find(|row| {
                row.key.feature == (handle.edge / 3) as u64
                    && (-row.penetration as f32) < CONTACT_RANGE as f32
            }) {
                friction::initialize(
                    &self.bodies[&row.key.a],
                    &self.bodies[&row.key.b],
                    &mut row,
                );
                return Some((row, id));
            }
        }
        None
    }

    pub(super) fn solve_contacts(&mut self, scheduled: Option<ContactKey>) -> Result<bool> {
        self.solve_contacts_in(scheduled, None, None)
    }
    pub(super) fn solve_contacts_in(
        &mut self,
        scheduled: Option<ContactKey>,
        scope: Option<&BTreeSet<u32>>,
        prepared: Option<&[(ContactKey, friction::ContactGeometry)]>,
    ) -> Result<bool> {
        #[cfg(feature = "physics-profile")]
        let _span = profiling::span(profiling::Component::ContactSolve);
        let geometry = prepared.unwrap_or_default();
        let scheduled = scheduled.map(|key| {
            self.rechecked_convex_face(key)
                .map_or(key, |feature| ContactKey { feature, ..key })
        });
        let impact = scheduled.is_some();
        let mut impact_island_buf;
        let mut impact_pending_buf;
        let mut island_spans;
        let has_impact_bodies = if let Some(key) = scheduled {
            impact_island_buf = std::mem::take(&mut self.contact_response_scratch.impact_island);
            impact_pending_buf =
                std::mem::take(&mut self.contact_response_scratch.impact_island_pending);
            island_spans = std::mem::take(&mut self.contact_response_scratch.island_spans);
            self.impact_island_into(key, &mut impact_island_buf, &mut impact_pending_buf);
            true
        } else {
            impact_island_buf = FastSet::default();
            impact_pending_buf = Vec::new();
            island_spans = Vec::new();
            false
        };
        let all_friction = self.contacts.all_have_friction();
        let result = (|| -> Result<bool> {
            if self.any_deferred_orientation {
                if let Some(trigger) = scheduled {
                    if all_friction {
                        for &id in impact_island_buf.iter() {
                            self.bodies
                                .get_mut(&id)
                                .unwrap()
                                .ensure_orientation_sampled()?;
                        }
                        self.bodies
                            .get_mut(&trigger.a)
                            .unwrap()
                            .ensure_orientation_sampled()?;
                        self.bodies
                            .get_mut(&trigger.b)
                            .unwrap()
                            .ensure_orientation_sampled()?;
                    } else {
                        self.flush_all_deferred_orientations()?;
                    }
                } else {
                    self.flush_all_deferred_orientations()?;
                }
            }
            let affected_filter = if has_impact_bodies {
                self.collect_island_spans(&impact_island_buf, &mut island_spans);
                Some(BodyFilter::Island(&impact_island_buf, &island_spans))
            } else {
                scope.map(BodyFilter::Scope)
            };
            let mut contacts = self.detect_contacts(scheduled, affected_filter, geometry);
            let unit_contact = scheduled
                .and_then(|trigger| self.grow_unit_contact(trigger, &contacts))
                .map(|(row, id)| {
                    if impact_island_buf.insert(id) {
                        self.collect_island_spans(&impact_island_buf, &mut island_spans);
                    }
                    let key = row.key;
                    contacts.push(row);
                    contacts.sort_by_key(|row| row.key);
                    (key, id)
                });
            #[cfg(feature = "physics-profile")]
            let _response = profiling::span(profiling::Component::ContactResponse);
            // PSI preparation visited every awake persistent row before the
            // controllers changed velocities. An isolated singleton needs no
            // scan of the disconnected sleeping pairs.
            if !impact
                && scope.is_none()
                && prepared.is_some()
                && geometry.len() <= 1
                && self.pending_friction_disconnects.is_empty()
                && contacts.len() <= 1
                && all_friction
                && self.friction_pairs.len() == self.contacts.pair_count()
                && contacts
                    .iter()
                    .all(|row| geometry.first().is_some_and(|g| g.0 == row.key))
                && self
                    .joints
                    .values()
                    .map(|j| &j.anchors)
                    .chain(self.springs.values().map(|s| &s.anchors))
                    .all(|j| {
                        [j.a, j.b]
                            .into_iter()
                            .all(|id| self.bodies[&id].fixed || self.bodies[&id].sleeping)
                    })
            {
                if geometry.is_empty() {
                    self.contact_rows = contacts;
                    return Ok(true);
                }
                let (key, cached) = geometry[0];
                let a = &self.bodies[&key.a];
                let b = &self.bodies[&key.b];
                if a.fixed || b.fixed || a.sleeping == b.sleeping {
                    let row = self.contacts.get_mut(&key).unwrap();
                    if friction::persistent(contacts.first().unwrap_or(row)) {
                        if let Some(fresh) = contacts.pop() {
                            *row = fresh;
                        }
                        let (a, b) = body_pair_mut(&mut self.bodies, key.a, key.b);
                        friction::solve_tangent(
                            a,
                            b,
                            row,
                            self.psi,
                            self.inverse_psi,
                            None,
                            Some(cached),
                        );
                        friction::solve_normal(a, b, row, self.inverse_psi, Some(cached));
                        self.contact_rows = contacts;
                        return Ok(true);
                    }
                }
            }
            let in_scope = |key: ContactKey| {
                scope.is_none_or(|ids| {
                    let ends = [key.a, key.b];
                    ends.iter().any(|id| ids.contains(id))
                        && ends.iter().all(|id| {
                            let body = &self.bodies[id];
                            body.fixed || body.sleeping || ids.contains(id)
                        })
                })
            };
            // A sleeping island without an edge to the active solve keeps its
            // contact rows in place. A new collision or a joint to a sleeping
            // partner can wake the island within this call.
            let inactive = |id: u32| {
                let b = &self.bodies[&id];
                b.fixed || b.sleeping
            };
            let crosses_sleep = |a: u32, b: u32| {
                let a = &self.bodies[&a];
                let b = &self.bodies[&b];
                !a.fixed && !b.fixed && a.sleeping != b.sleeping
            };
            let island = (has_impact_bodies && scope.is_none() && all_friction)
                .then_some(&impact_island_buf);
            let outside_island = |key: ContactKey| {
                island.is_some_and(|ids| !ids.contains(&key.a) && !ids.contains(&key.b))
            };
            let separate = island.is_some()
                || scope.is_none()
                    && self.pending_friction_disconnects.is_empty()
                    && !contacts.iter().any(|c| crosses_sleep(c.key.a, c.key.b))
                    && !self
                        .friction_pairs
                        .iter()
                        .any(|&(a, b)| crosses_sleep(a, b))
                    && !self
                        .joints
                        .values()
                        .map(|j| &j.anchors)
                        .chain(self.springs.values().map(|s| &s.anchors))
                        .any(|j| crosses_sleep(j.a, j.b))
                    && scheduled.is_none_or(|k| {
                        ![k.a, k.b]
                            .iter()
                            .any(|id| self.bodies[id].sleeping && !self.bodies[id].fixed)
                    });
            let sleeping_row = |key: ContactKey| match island {
                Some(_) => outside_island(key),
                None => inactive(key.a) && inactive(key.b),
            };
            let dormant_count = if island.is_some() {
                let inside_count = island_spans
                    .iter()
                    .map(|&(_, start, end)| (end - start) as usize)
                    .sum::<usize>();
                let dormant = self.contacts.len() - inside_count;
                debug_assert_eq!(
                    dormant,
                    self.contacts
                        .values()
                        .filter(|c| outside_island(c.key))
                        .count()
                );
                dormant
            } else if separate {
                let mut dormant = 0usize;
                for &(packed, start, end) in self.contacts.pair_spans() {
                    let (a, b) = ContactMap::unpack_pair(packed);
                    if inactive(a) && inactive(b) {
                        dormant += (end - start) as usize;
                    }
                }
                dormant
            } else {
                let active = contacts.len();
                contacts.extend(
                    self.contacts
                        .values()
                        .filter(|c| sleeping_row(c.key))
                        .cloned(),
                );
                merge_contact_runs(
                    &mut contacts,
                    active,
                    &mut self.contact_response_scratch.merged_contacts,
                );
                0
            };
            let unaffected = scope.map(|_| {
                contacts.retain(|contact| in_scope(contact.key));
                self.contacts
                    .values()
                    .filter(|contact| !in_scope(contact.key))
                    .cloned()
                    .collect::<Vec<_>>()
            });
            if !impact {
                // A positive-gap polyhedron starts contact through a queued event.
                // A separated sphere/mesh pair also needs an admitted query.
                let existing_keys = self.contacts.keys_slice();
                let mut cm_idx = 0;
                contacts.retain(|contact| {
                    while cm_idx < existing_keys.len() && existing_keys[cm_idx] < contact.key {
                        cm_idx += 1;
                    }
                    let in_existing =
                        cm_idx < existing_keys.len() && existing_keys[cm_idx] == contact.key;
                    if in_existing {
                        return true;
                    }
                    let key = contact.key;
                    let a = &self.bodies[&key.a];
                    let b = &self.bodies[&key.b];
                    if matches!(
                        (&a.shape, &b.shape),
                        (Shape::Sphere(_), Shape::Convex(_)) | (Shape::Convex(_), Shape::Sphere(_))
                    ) {
                        // A sphere and a terminal ledge gain their first friction
                        // row at impact. A PSI can refresh an existing row, but
                        // triangles still overlapping after an intrusion do not
                        // each produce a new contact as the two bodies separate.
                        return false;
                    }
                    if contact.penetration >= 0. {
                        // A bulk refresh cannot create the skipped sphere pair
                        // while both cores already participate in friction.
                        if matches!((&a.shape, &b.shape), (Shape::Sphere(_), Shape::Sphere(_)))
                            && !self.contact_partners(a.id).is_empty()
                            && !self.contact_partners(b.id).is_empty()
                        {
                            return false;
                        }
                        return true;
                    }
                    if matches!((&a.shape, &b.shape), (Shape::Sphere(_), Shape::Sphere(_))) {
                        // A separated pair only gains a friction row when its
                        // timed mindist reaches the impact path (0x100181fe).
                        return false;
                    }
                    let query = match (&a.shape, &b.shape) {
                        (Shape::Sphere(_), Shape::TriangleMesh(_)) => Some((a.id, b.id)),
                        (Shape::TriangleMesh(_), Shape::Sphere(_)) => Some((b.id, a.id)),
                        _ => None,
                    };
                    if let Some((sphere, mesh)) = query {
                        // Being in the exact mindist list does not create a
                        // friction row. The static mesh's separated contacts
                        // enter through simulate_time_event (0x100181fe).
                        return !self.bodies[&mesh].fixed
                            && self.sphere_query_is_exact(sphere, mesh, key.feature as u32);
                    }
                    !matches!(key.region, ContactRegion::Polyhedron { .. })
                });
            }
            let scheduled = scheduled.map(|key| {
                contacts
                    .iter()
                    .find(|c| c.key.a == key.a && c.key.b == key.b && c.key.feature == key.feature)
                    .map_or(key, |c| c.key)
            });
            // The queue and the actual contact can refer to different
            // regions. Check the resolved contact key before allowing the
            // same exhausted impact to start again inside this PSI.
            if let Some(key) = scheduled
                && self.exhausted_impacts.contains(&key)
            {
                contacts.clear();
                self.contact_rows = contacts;
                return Ok(false);
            }
            if let Some(key) = scheduled
                && !contacts
                    .iter()
                    .any(|c| c.key == key && -c.penetration < f64::from(0.01_f32 + 0.01_f32 * 0.1_f32))
            {
                // Infinite-plane predictions can leave the finite face before
                // they fire. Recheck the triggering query before assembling an
                // impact system; a nearby triangle must not receive its impulse
                // at this rejected prediction's time.
                self.recheck_sphere_triangle(key, false);
                contacts.clear();
                self.contact_rows = contacts;
                return Ok(false);
            }
            // The tangential spring can still act on an old contact before
            // the pressure controller removes it. Scan both sorted slices linearly
            // so retained rows never shadow a fresh result.
            let detected = contacts.len();
            let mut det_idx = 0;
            if island.is_some() {
                let rows = self.contacts.values_slice();
                for &(_, start, end) in &island_spans {
                    for contact in &rows[start as usize..end as usize] {
                        while det_idx < detected && contacts[det_idx].key < contact.key {
                            det_idx += 1;
                        }
                        let already_detected =
                            det_idx < detected && contacts[det_idx].key == contact.key;
                        if !already_detected {
                            contacts.push(contact.clone());
                        }
                    }
                }
            } else {
                for contact in self.contacts.values() {
                    while det_idx < detected && contacts[det_idx].key < contact.key {
                        det_idx += 1;
                    }
                    let already_detected =
                        det_idx < detected && contacts[det_idx].key == contact.key;
                    if contact.friction.is_some()
                        && !(separate && sleeping_row(contact.key))
                        && !already_detected
                        && in_scope(contact.key)
                    {
                        contacts.push(contact.clone());
                    }
                }
            }
            // With one persistent awake row, the native tangent and static
            // controllers act on the same pair, with no ordering or fusion work.
            // Sleeping constraints cannot intervene in this closed component.
            if !impact
                && separate
                && scope.is_none()
                && contacts.len() <= 1
                && contacts.len() + dormant_count == self.contacts.len()
                && self
                    .joints
                    .values()
                    .all(|j| inactive(j.anchors.a) && inactive(j.anchors.b))
                && contacts
                    .iter()
                    .all(|c| self.contacts.contains_key(&c.key) && friction::persistent(c))
            {
                if let Some(mut row) = contacts.pop() {
                    let key = row.key;
                    let (a, b) = body_pair_mut(&mut self.bodies, key.a, key.b);
                    let cached = friction::ContactGeometry::find(geometry, key);
                    friction::solve_tangent(
                        a,
                        b,
                        &mut row,
                        self.psi,
                        self.inverse_psi,
                        None,
                        cached,
                    );
                    friction::solve_normal(a, b, &mut row, self.inverse_psi, cached);
                    *self.contacts.get_mut(&key).unwrap() = row;
                }
                self.contact_rows = contacts;
                return Ok(true);
            }
            merge_contact_runs(
                &mut contacts,
                detected,
                &mut self.contact_response_scratch.merged_contacts,
            );
            if let Some(trigger) = scheduled {
                // The queued mindist starts the impact system. Other approaching
                // contacts are processed after that trigger, including triangles
                // sharing its edge; their geometric feature numbers are not an
                // impact priority.
                let start = contacts.partition_point(|c| c.key < trigger);
                if start > 0 {
                    let count = contacts[start..].partition_point(|c| c.key == trigger);
                    contacts[..start + count].rotate_right(count);
                }
            }
            let mut scratch = std::mem::take(&mut self.contact_response_scratch);
            let impact_bodies = &impact_island_buf;
            let synchronized = &mut scratch.synchronized;
            synchronized.clear();
            if impact {
                for id in impact_bodies.iter() {
                    let body = self.bodies.get_mut(id).unwrap();
                    body.ensure_angular_published();
                    synchronized.insert(*id, body.pre_impact_pose());
                }
            }
            let known = &mut scratch.known;
            known.clear();
            if let Some(key) = scheduled {
                if !self.bodies[&key.a].fixed {
                    known.push(key.a);
                }
                if key.b != key.a && !self.bodies[&key.b].fixed {
                    known.push(key.b);
                }
            }
            let remaining = self.clock.last_psi_seconds + self.psi - self.clock.time_seconds;
            let mut grown_contact = unit_contact;
            let outcome: Result<()> = (|| {
                if let Some(trigger) = scheduled {
                    let a = &self.bodies[&trigger.a];
                    let b = &self.bodies[&trigger.b];
                    let (reviving, other) = if a.sleeping { (a, b) } else { (b, a) };
                    if unit_contact.is_none()
                        && !reviving.fixed
                        && reviving.sleeping
                        && !other.fixed
                        && !other.sleeping
                        && !self.contacts.values().any(|row| {
                            [row.key.a, row.key.b].contains(&other.id) && row.friction.is_some()
                        })
                    {
                        // grow_friction_system (ivp_friction.cxx, 0x1001d4d0)
                        // visits exact synapses in list order and creates a contact
                        // at 0x1001d59b before impact synchronization (0x100240f8).
                        // The first contact creates the other core's friction system
                        // and blocks further admissions for the same core.
                        let candidate = contacts
                            .iter_mut()
                            .filter(|row| {
                                row.key.a == trigger.a
                                    && row.key.b == trigger.b
                                    && (row.key == trigger || row.exact_convex_order.is_some())
                                    && (-row.penetration as f32) < 0.045_f32
                            })
                            .max_by_key(|row| row.exact_convex_order);
                        if let Some(contact) = candidate {
                            friction::initialize(a, b, contact);
                            grown_contact = Some((contact.key, reviving.id));
                        }
                    }
                    if let Some((_, id)) = unit_contact {
                        let body = self.bodies.get_mut(&id).unwrap();
                        body.revive_at_impact(self.clock.time_seconds, remaining);
                        body.cache_revived_object_pose(self.clock.time_seconds);
                    }
                    for &id in known.iter() {
                        let body = self.bodies.get_mut(&id).unwrap();
                        if body.sleeping {
                            // do_impact revives the trigger cores at 0x100240c1
                            // before synchronizing them at 0x100240f8. The zero-speed
                            // PSI setup writes the reciprocal of the remaining time
                            // at 0x1000cc8c, which synchronization reads at 0x1000d03b.
                            body.revive_at_impact(self.clock.time_seconds, remaining);
                            body.cache_revived_object_pose(self.clock.time_seconds);
                        }
                        body.synchronize_impact(self.clock.time_seconds)?;
                    }
                    for contact in contacts.iter_mut().filter(|row| row.key == trigger) {
                        let a = &self.bodies[&trigger.a];
                        let b = &self.bodies[&trigger.b];
                        friction::refresh_contact(a, b, contact, self.clock.time_seconds);
                        let _ = friction::prepare(a, b, contact, self.clock.time_seconds);
                    }
                }
                // `contacts` is sorted by `key` except possibly index 0 when
                // `impact` promotes `scheduled` to the front. Compute `existing`
                // via O(1) pair index for small islands or linear merge otherwise.
            let existing_flags = &mut scratch.existing;
            existing_flags.clear();
            existing_flags.resize(contacts.len(), false);
            if island.is_some() && contacts.len() <= 16 {
                for (i, c) in contacts.iter().enumerate() {
                    existing_flags[i] = self.contacts.contains_key(&c.key);
                }
            } else {
                let cm_keys = self.contacts.keys_slice();
                let start_idx = if impact && !contacts.is_empty() && scheduled == Some(contacts[0].key) {
                    existing_flags[0] = self.contacts.contains_key(&contacts[0].key);
                    1
                } else {
                    0
                };
                let mut cm_idx = 0;
                for (i, c) in contacts.iter().enumerate().skip(start_idx) {
                    while cm_idx < cm_keys.len() && cm_keys[cm_idx] < c.key {
                        cm_idx += 1;
                    }
                    if cm_idx < cm_keys.len() && cm_keys[cm_idx] == c.key {
                        existing_flags[i] = true;
                    }
                }
            }
            let impacts = &mut scratch.impacts;
            impacts.clear();
            for (c, &existing) in contacts.iter().zip(existing_flags.iter()) {
                let triggering = scheduled == Some(c.key);
                let eligible = if impact {
                    (triggering || existing)
                        && (impact_bodies.contains(&c.key.a) || impact_bodies.contains(&c.key.b))
                } else {
                    !existing
                };
                if !eligible {
                    continue;
                }
                self.bodies.get_mut(&c.key.a).unwrap().ensure_angular_published();
                self.bodies.get_mut(&c.key.b).unwrap().ensure_angular_published();
                let a = &self.bodies[&c.key.a];
                let b = &self.bodies[&c.key.b];
                let relative = sub(a.speed_at(c.point), b.speed_at(c.point));
                // A queued face event can recalculate to a separating
                // edge. The native impact system still admits that
                // trigger and performs its low-speed rescue response.
                if triggering || dot(relative, c.normal) < -1e-10 {
                    impacts.push((
                        c.key,
                        CollisionEvent {
                            a: c.key.a,
                            b: c.key.b,
                            point: c.point,
                            normal: c.normal,
                            relative_velocity: relative,
                            time_seconds: self.clock.time_seconds,
                        },
                    ));
                }
            }
            let impact_keys = &mut scratch.impact_keys;
            impact_keys.clear();
            for (key, _) in impacts.iter() {
                impact_keys.insert(*key);
            }
            let impacted = &mut scratch.impacted;
            impacted.clear();
            if !impact && !impact_keys.is_empty() {
                for k in impact_keys.iter() {
                    impacted.insert(k.a);
                    impacted.insert(k.b);
                }
            }
            let track_rechecks = impact && !self.failed_convex_events.is_empty();
            let impact_recheck_order = &mut scratch.impact_recheck_order;
            impact_recheck_order.clear();
            let resolved = &mut scratch.resolved;
            resolved.clear();
            if let Some((key, _)) = grown_contact {
                resolved.insert(key);
            }
            if !impact_keys.is_empty() {
                for contact in &mut contacts {
                    if !impact_keys.contains(&contact.key)
                        || (impact && scheduled.is_some_and(|key| key != contact.key))
                    {
                        continue;
                    }
                    let (a, b) = body_pair_mut(&mut self.bodies, contact.key.a, contact.key.b);
                    let response = impact::resolve(
                        a,
                        b,
                        contact,
                        self.psi,
                        &self.angular_speed_limit,
                        impact,
                        None,
                    );
                    if response.changed {
                        resolved.insert(contact.key);
                        impacted.extend(response.pushed.into_iter().flatten());
                        // The trigger's two cores start on the native impact
                        // system's affected list, even when one impulse is delayed.
                        if impact {
                            impacted.extend(known.iter().copied());
                        }
                        if track_rechecks {
                            // The impact system starts with the contact's synapses
                            // in their stored order (ivp_impact.cxx).
                            let first = contact
                                .friction
                                .as_ref()
                                .map_or(contact.key.a, |row| row.body_id());
                            let second = if first == contact.key.a {
                                contact.key.b
                            } else {
                                contact.key.a
                            };
                            impact_recheck_order.extend(
                                [first, second].into_iter().filter(|id| known.contains(id)),
                            );
                        }
                    }
                }
            }
            if impact {
                // The persistent contact map is unchanged until all propagated
                // impulses have been processed.
                let rows = &mut scratch.impact_rows;
                rows.clear();
                rows.extend(contacts.iter().zip(existing_flags.iter()).map(
                    |(contact, &persistent)| types::ImpactRow {
                        persistent,
                        resolved: resolved.contains(&contact.key),
                        unchanged: false,
                        pushes: 0,
                        geometry: None,
                        prediction: None,
                    },
                ));
                // Pair contacts are appended by creation and visited backwards.
                // Their geometric feature keys do not define impact priority.
                let impact_order = &mut scratch.impact_order;
                impact_order.clear();
                impact_order.extend(0..contacts.len());
                if impact_order.len() > 1 {
                    impact_order.sort_by(|&i, &j| {
                        let pair = |i: usize| (contacts[i].key.a, contacts[i].key.b);
                        let start = scheduled.map(|k| (k.a, k.b));
                        (Some(pair(j)) == start)
                            .cmp(&(Some(pair(i)) == start))
                            .then_with(|| pair(i).cmp(&pair(j)))
                            .then_with(|| contacts[j].first_seen.total_cmp(&contacts[i].first_seen))
                            .then(i.cmp(&j))
                    });
                }
                // The trigger is followed by up to 5001 propagated pushes.
                // A saturated contact records 5002 impacts on the moving core.
                const LAST_PUSH: usize = 5000;
                for push_index in 0..=LAST_PUSH {
                    let mut worst = None;
                    let mut distance = 0.01_f32;
                    for &index in impact_order.iter() {
                        let contact = &mut contacts[index];
                        let row = &mut rows[index];
                        if row.unchanged
                            || (!row.persistent && !row.resolved)
                            || (!impacted.contains(&contact.key.a)
                                && !impacted.contains(&contact.key.b))
                        {
                            continue;
                        }
                        let a = &self.bodies[&contact.key.a];
                        let b = &self.bodies[&contact.key.b];
                        // The original row keeps its anchors and normal moment arms
                        // even if an adjacent core is synchronized during the impact.
                        if row.geometry.is_none() {
                            if scheduled != Some(contact.key) {
                                let _ = friction::prepare(a, b, contact, self.clock.time_seconds);
                            }
                            row.geometry = friction::impact_geometry(a, b, contact);
                        }
                        let Some(geometry) = row.geometry else {
                            continue;
                        };
                        if row.prediction.is_none() {
                            row.prediction =
                                friction::impact_prediction(a, b, contact, geometry, self.psi);
                        }
                        if let Some((predicted, addon)) = row.prediction {
                            if predicted < distance {
                                distance = predicted;
                                worst = Some((index, geometry.anchors, addon));
                            }
                        }
                    }
                    let Some((index, anchors, addon)) = worst else {
                        break;
                    };
                    let contact = &mut contacts[index];
                    for id in [contact.key.a, contact.key.b] {
                        if !self.bodies[&id].fixed && !known.contains(&id) {
                            known.push(id);
                            self.bodies
                                .get_mut(&id)
                                .unwrap()
                                .synchronize_impact(self.clock.time_seconds)?;
                        }
                    }
                    let (a, b) = body_pair_mut(&mut self.bodies, contact.key.a, contact.key.b);
                    rows[index].pushes += 1;
                    let count = rows[index].pushes;
                    let response = impact::resolve(
                        a,
                        b,
                        contact,
                        self.psi,
                        &self.angular_speed_limit,
                        true,
                        Some((anchors, addon, count)),
                    );
                    if push_index == LAST_PUSH
                        && let Some(key) = scheduled
                    {
                        self.exhausted_impacts.push(key);
                    }
                    if response.changed {
                        rows[index].resolved = true;
                        resolved.insert(contact.key);
                        for row in rows.iter_mut() {
                            row.unchanged = false;
                        }
                        if track_rechecks {
                            // Subsequent pushes append previously untouched
                            // cores in reverse solver-side order.
                            impact_recheck_order.extend(
                                response
                                    .pushed
                                    .into_iter()
                                    .rev()
                                    .flatten()
                                    .filter(|id| !impacted.contains(id)),
                            );
                        }
                        // The first push on an adjacent core extends the system
                        // with its other pairs. A later push on that core also
                        // invalidates the predictions already in the system.
                        let invalidated = response
                            .pushed
                            .map(|id| id.filter(|&id| !impacted.insert(id)));
                        if invalidated != [None; 2] {
                            for (contact, row) in contacts.iter().zip(rows.iter_mut()) {
                                if invalidated.contains(&Some(contact.key.a))
                                    || invalidated.contains(&Some(contact.key.b))
                                {
                                    row.prediction = None;
                                }
                            }
                        }
                    } else {
                        rows[index].unchanged = true;
                    }
                }
            }
            for &id in known.iter() {
                if !impacted.contains(&id) {
                    self.bodies
                        .get_mut(&id)
                        .unwrap()
                        .undo_impact_sync(&synchronized[&id]);
                }
            }
            let mut retain_idx = 0;
            let mut retain_write = 0;
            contacts.retain(|c| {
                let existing = existing_flags[retain_idx];
                retain_idx += 1;
                let keep = existing
                    || resolved.contains(&c.key)
                    || (!impact && !impact_keys.contains(&c.key));
                if keep {
                    existing_flags[retain_write] = existing;
                    retain_write += 1;
                }
                keep
            });
            existing_flags.truncate(retain_write);
            if impact {
                for contact in &mut contacts {
                    if ![contact.key.a, contact.key.b]
                        .iter()
                        .any(|id| impacted.contains(id) && !self.bodies[id].fixed)
                    {
                        continue;
                    }
                    let _ = friction::prepare(
                        &self.bodies[&contact.key.a],
                        &self.bodies[&contact.key.b],
                        contact,
                        self.clock.time_seconds,
                    );
                }
                let impacted_sorted = &mut scratch.impacted_sorted;
                impacted_sorted.clear();
                impacted_sorted.extend(impacted.iter().copied());
                if impacted_sorted.len() > 1 {
                    impacted_sorted.sort_unstable();
                }
                let defer_impact_sample = impact_recheck_order.is_empty();
                for id in impacted_sorted.iter() {
                    let body = self.bodies.get_mut(id).unwrap();
                    if synchronized[id].sleeping {
                        // Revival belongs to the contact, even when its impulse
                        // is queued for the next PSI instead of applied here.
                        body.sleeping = false;
                        body.movement.revive(self.clock.time_seconds);
                    }
                    if !body.fixed && remaining > 0. {
                        if defer_impact_sample {
                            body.update_interpolation_deferred(
                                self.clock.time_seconds,
                                remaining,
                                &self.angular_speed_limit,
                                true,
                            )?;
                            self.any_deferred_orientation = true;
                        } else {
                            body.update_interpolation(
                                self.clock.time_seconds,
                                remaining,
                                &self.angular_speed_limit,
                                true,
                            )?;
                        }
                    }
                }
                // A collision also revives untouched cores in the trigger's
                // previously sleeping unit. These keep their stationary pose
                // and participate in the next PSI even without a direct push.
                if let Some(key) = scheduled.filter(|key| resolved.contains(key)) {
                    let targets = [key.a, key.b].map(|id| {
                        synchronized
                            .get(&id)
                            .filter(|body| body.sleeping)
                            .map(|_| id)
                    });
                    self.revive_impact_neighbors(targets, remaining);
                }
                if !impact_recheck_order.is_empty() {
                    polyhedron::recheck_failed_convex_after_impact(self, &impact_recheck_order)?;
                }
            }
            // An impulse can wake a sleeping dynamic neighbor during an
            // iteration. Retain every contact reachable from an awake body or
            // joint, but do not traverse through fixed floors into sleeping islands.
            let friction_impact = impact && contacts.iter().all(|c| c.friction.is_some());
            // When `separate && !impact && scope.is_none()`, we already proved no
            // contact, joint, or spring bridges awake and sleeping bodies, so
            // reachability equals `!fixed && !sleeping` without building `FastSet`.
            let separate_psi_reach = !impact && separate && scope.is_none();
            let reachable = &mut scratch.reachable;
            reachable.clear();
            if !friction_impact && !separate_psi_reach {
                for b in self.awake_bodies() {
                    if scope.is_none_or(|ids| ids.contains(&b.id)) {
                        reachable.insert(b.id);
                    }
                }
                while reachable.len() < self.movable_ids.len() {
                    let size = reachable.len();
                    for c in &contacts {
                        if reachable.contains(&c.key.a) || reachable.contains(&c.key.b) {
                            for id in [c.key.a, c.key.b] {
                                if !self.bodies[&id].fixed {
                                    reachable.insert(id);
                                }
                            }
                        }
                    }
                    for joint in self
                        .joints
                        .values()
                        .map(|j| &j.anchors)
                        .chain(self.springs.values().map(|s| &s.anchors))
                    {
                        if reachable.contains(&joint.a) || reachable.contains(&joint.b) {
                            for id in [joint.a, joint.b] {
                                if !self.bodies[&id].fixed {
                                    reachable.insert(id);
                                }
                            }
                        }
                    }
                    if reachable.len() == size {
                        break;
                    }
                }
            }
            for (i, c) in contacts.iter().enumerate() {
                if c.friction.is_some()
                    && !friction::broken(c)
                    && !(all_friction && existing_flags[i])
                    && self
                        .contacts
                        .get(&c.key)
                        .is_none_or(|old| old.friction.is_none())
                {
                    let first = c.friction.as_ref().unwrap().body_id();
                    let second = if first == c.key.a { c.key.b } else { c.key.a };
                    self.core_vectors.connect(first, second, &self.bodies);
                }
            }
            let in_friction = &mut scratch.in_friction;
            in_friction.clear();
            in_friction.resize(contacts.len(), false);
            let mut friction_count = 0usize;
            if !impact {
                let pair_indices = &mut scratch.pair_indices;
                let pair_groups = &mut scratch.pair_groups;
                pair_indices.clear();
                pair_groups.clear();
                let has_impacts = !impact_keys.is_empty();
                for (i, c) in contacts.iter().enumerate() {
                    let is_reachable = if separate_psi_reach {
                        let a = &self.bodies[&c.key.a];
                        let b = &self.bodies[&c.key.b];
                        (!a.fixed && !a.sleeping) || (!b.fixed && !b.sleeping)
                    } else {
                        reachable.contains(&c.key.a) || reachable.contains(&c.key.b)
                    };
                    if (!has_impacts || !impact_keys.contains(&c.key))
                        && c.friction.is_some()
                        && is_reachable
                    {
                        let pair = (c.key.a, c.key.b);
                        let pos = pair_indices.len();
                        pair_indices.push(i);
                        if let Some((last_pair, range)) = pair_groups.last_mut()
                            && *last_pair == pair
                        {
                            range.end = pos + 1;
                        } else {
                            pair_groups.push((pair, pos..pos + 1));
                        }
                    }
                }
                // The retained pair vector is visited backwards (0x1000b190).
                // New pairs use key order before the retained pairs.
                let pair_group_used = &mut scratch.pair_group_used;
                let ordered_groups = &mut scratch.ordered_groups;
                pair_group_used.clear();
                pair_group_used.resize(pair_groups.len(), false);
                ordered_groups.clear();
                if pair_groups.len() > 1 {
                    for &pair in self.friction_pairs.iter().rev() {
                        if let Ok(gi) = pair_groups.binary_search_by_key(&pair, |&(p, _)| p)
                            && !pair_group_used[gi]
                        {
                            pair_group_used[gi] = true;
                            ordered_groups.push(gi);
                            if ordered_groups.len() == pair_groups.len() {
                                break;
                            }
                        }
                    }
                }
                // A PSI with exactly its retained rows has the same pressure
                // systems as the pre-controller pass. A disconnected sleeping
                // component cannot contribute rows to an active controller.
                let retained = scope.is_none()
                    && separate
                    && impact_keys.is_empty()
                    && self.pending_friction_disconnects.is_empty()
                    && contacts.len() == geometry.len()
                    && contacts.len() + dormant_count == self.contacts.len()
                    && contacts
                        .iter()
                        .zip(geometry)
                        .all(|(row, &(key, _))| row.key == key && row.friction.is_some());
                let geom_idx = &mut scratch.geom_idx;
                geom_idx.clear();
                if !retained && !geometry.is_empty() {
                    geom_idx.resize(contacts.len(), u32::MAX);
                    let mut gi = 0usize;
                    for (ci, c) in contacts.iter().enumerate() {
                        while gi < geometry.len() && geometry[gi].0 < c.key {
                            gi += 1;
                        }
                        if gi < geometry.len() && geometry[gi].0 == c.key {
                            geom_idx[ci] = gi as u32;
                            gi += 1;
                        }
                    }
                }
                let single_pair_system = pair_groups.len() <= 1
                    && self.pending_friction_disconnects.is_empty()
                    && contacts.len() == pair_indices.len();
                let computed;
                let before_pressure = if single_pair_system {
                    None
                } else if let Some(cached) = self.friction_systems.get().filter(|_| retained) {
                    Some(cached)
                } else {
                    computed = friction::systems(
                        &self.bodies,
                        contacts.iter().filter(|c| {
                            c.friction.is_some() && (!has_impacts || !impact_keys.contains(&c.key))
                        }),
                        &self.pending_friction_disconnects,
                    );
                    Some(&computed)
                };
                let has_transferred = !self.transferred_friction_rows.is_empty();
                let new_group_iter = (0..pair_groups.len()).filter(|&gi| !pair_group_used[gi]);
                for gi in new_group_iter.chain(ordered_groups.iter().copied()) {
                    let ((aid, bid), range) = (pair_groups[gi].0, pair_groups[gi].1.clone());
                    let indices = &mut pair_indices[range];
                    // The pair's contact vector appends new contacts and visits
                    // them backwards. Its order is independent of the pressure
                    // system's importance-sorted list.
                    let transferred = if has_transferred {
                        self.transferred_friction_rows.get(&(aid, bid))
                    } else {
                        None
                    };
                    if indices.len() > 1 {
                        if let Some(keys) = transferred {
                            let rank = |key| keys.iter().position(|&row| row == key);
                            indices.sort_by(|&a, &b| {
                                rank(contacts[a].key)
                                    .cmp(&rank(contacts[b].key))
                                    .then_with(|| {
                                        contacts[b].first_seen.total_cmp(&contacts[a].first_seen)
                                    })
                                    .then(contacts[a].key.cmp(&contacts[b].key))
                            });
                        } else {
                            indices.sort_by(|&a, &b| {
                                contacts[b]
                                    .first_seen
                                    .total_cmp(&contacts[a].first_seen)
                                    .then(contacts[a].key.cmp(&contacts[b].key))
                            });
                        }
                    }
                    let (a, b) = body_pair_mut(&mut self.bodies, aid, bid);
                    let multi_contact = if let Some(bp) = before_pressure {
                        [aid, bid].into_iter().any(|id| bp.row_count(id) > 1)
                    } else {
                        (!a.fixed || !b.fixed) && indices.len() > 1
                    };
                    let shared = multi_contact.then(|| {
                        friction::shared_spring(
                            indices.iter().map(|&i| &contacts[i]),
                            a,
                            b,
                            self.psi,
                        )
                    });
                    for &i in indices.iter() {
                        let cached = if retained {
                            Some(geometry[i].1)
                        } else if geometry.is_empty() {
                            None
                        } else {
                            let g = geom_idx[i];
                            (g != u32::MAX).then(|| geometry[g as usize].1)
                        };
                        friction::solve_tangent(
                            a,
                            b,
                            &mut contacts[i],
                            self.psi,
                            self.inverse_psi,
                            shared,
                            cached,
                        );
                    }
                    // Multi-contact systems accumulate tangent energy and advance
                    // each pair's easing clock. The singleton controller updates
                    // the contact's spring energy but discards the returned change.
                    if multi_contact {
                        let energy = indices.iter().fold(0., |sum, &i| {
                            add_single(sum, friction::energy_change(&contacts[i]))
                        });
                        if energy > 0. {
                            let state =
                                self.friction_energy.entry((aid, bid)).or_insert_with(|| {
                                    friction::PairEnergy::new(
                                        contacts[indices[0]].friction.as_ref().unwrap().body_id(),
                                    )
                                });
                            state.integrated = add_single(state.integrated, energy);
                        }
                        let counter = self.friction_easing.entry((aid, bid)).or_insert(1);
                        if trace::settings().easing.is_some_and(|start| {
                            self.clock.time_seconds >= start
                                && self.clock.time_seconds < start + 0.1
                        }) {
                            eprintln!(
                                "EASE_CLOCK time={} pair={aid},{bid} counter={counter} contacts={}",
                                self.clock.time_seconds,
                                indices.len()
                            );
                        }
                        *counter -= 1;
                        if *counter == 0 {
                            friction::ease_pair(
                                &mut contacts,
                                indices,
                                a,
                                b,
                                transferred.is_some(),
                            );
                            *counter = 5;
                        }
                    }
                    for &i in indices.iter() {
                        if !in_friction[i] {
                            in_friction[i] = true;
                            friction_count += 1;
                        }
                    }
                }
                // Constraint controllers run after tangential friction and before
                // static pressure, in the simulation unit's controller order.
                if self.joint_order.is_none() {
                    self.joint_order = Some(self.constraint_order());
                }
                for joint in self
                    .joint_order
                    .as_ref()
                    .unwrap()
                    .iter()
                    .map(|id| &self.joints[id])
                {
                    if !joint.is_coupled() {
                        continue;
                    }
                    let active_joint = if separate_psi_reach {
                        let a = &self.bodies[&joint.anchors.a];
                        let b = &self.bodies[&joint.anchors.b];
                        (!a.fixed && !a.sleeping) || (!b.fixed && !b.sleeping)
                    } else {
                        reachable.contains(&joint.anchors.a) || reachable.contains(&joint.anchors.b)
                    };
                    if !active_joint {
                        continue;
                    }
                    let (a, b) = body_pair_mut(&mut self.bodies, joint.anchors.a, joint.anchors.b);
                    joint.solve_coupled(a, b, self.psi);
                }
                // Separated contacts still contribute their saved pressure to
                // the tangent controller, then expire before pressure solving.
                for (i, contact) in contacts.iter_mut().enumerate() {
                    if in_friction[i] {
                        friction::expire_after_tangent(contact);
                    }
                }
                // The original static controller solves every remaining row
                // before disconnecting components (0x1001d6dc, 0x1001d71e).
                // The tangent and static controllers share the friction system.
                // Reachability closes over contact edges before either runs.
                // Pending splits can bridge that closure to inactive rows.
                let system_entries = &mut scratch.system_entries;
                system_entries.clear();
                if let Some(before_pressure) = before_pressure {
                    let restricted;
                    let owners = if self.pending_friction_disconnects.is_empty()
                        || friction_count == before_pressure.total_rows
                    {
                        &before_pressure.owners
                    } else {
                        restricted = friction::system_roots(
                            &self.bodies,
                            contacts
                                .iter()
                                .enumerate()
                                .filter(|&(i, _)| in_friction[i])
                                .map(|(_, c)| (c.key.a, c.key.b))
                                .chain(self.pending_friction_disconnects.iter().copied()),
                        );
                        &restricted
                    };
                    for (index, contact) in
                        contacts.iter().enumerate().filter(|&(i, _)| in_friction[i])
                    {
                        if let Some(&owner) = owners
                            .get(&contact.key.a)
                            .or_else(|| owners.get(&contact.key.b))
                        {
                            system_entries.push((owner, index));
                        }
                    }
                    system_entries.sort_unstable();
                } else if let Some(&((aid, bid), _)) = pair_groups.first()
                    && (!self.bodies[&aid].fixed || !self.bodies[&bid].fixed)
                {
                    for (index, _) in contacts.iter().enumerate().filter(|&(i, _)| in_friction[i]) {
                        system_entries.push((0, index));
                    }
                }
                if system_entries.len() > 1 {
                    if self.friction_order_dirty {
                        self.friction_order_index.clear();
                        for (slot, &key) in self.friction_order.iter().enumerate() {
                            self.friction_order_index.insert(key, slot);
                        }
                        self.friction_order_dirty = false;
                    }
                }
                let system_indices = &mut scratch.system_indices;
                for group in system_entries.chunk_by(|a, b| a.0 == b.0) {
                    if group.len() > 1 {
                        // do_friction_system sorts only its own linked list
                        // (0x10036c60). A sleeping system keeps its last order
                        // for a later fusion, even if its last pressure solve
                        // changed the contact importance counters.
                        let order = &mut self.pressure_scratch.row_order;
                        let slots = &mut self.pressure_scratch.row_slots;
                        order.clear();
                        slots.clear();
                        for &(_, index) in group {
                            let contact = &contacts[index];
                            let rank = self.friction_order_index.get(&contact.key).copied();
                            slots.extend(rank);
                            order.push((
                                friction::importance(contact),
                                rank.unwrap_or(usize::MAX),
                                index,
                            ));
                        }
                        order.sort_unstable();
                        slots.sort_unstable();
                        let existing = order.iter().filter(|(_, rank, _)| *rank != usize::MAX);
                        for (&slot, &(_, _, index)) in slots.iter().zip(existing) {
                            let key = contacts[index].key;
                            self.friction_order[slot] = key;
                            self.friction_order_index.insert(key, slot);
                        }
                        system_indices.clear();
                        system_indices.extend(order.iter().map(|&(_, _, sorted)| sorted));
                        friction::solve_normal_system(
                            &mut self.bodies,
                            &mut contacts,
                            system_indices,
                            self.inverse_psi,
                            self.gravity_length,
                            geometry,
                            &self.core_vectors,
                            &mut self.pressure_scratch,
                        );
                    } else {
                        let idx = group[0].1;
                        let contact = &mut contacts[idx];
                        let (a, b) = body_pair_mut(&mut self.bodies, contact.key.a, contact.key.b);
                        let cached = if retained {
                            Some(geometry[idx].1)
                        } else if geometry.is_empty() {
                            None
                        } else {
                            let g = geom_idx[idx];
                            (g != u32::MAX).then(|| geometry[g as usize].1)
                        };
                        friction::solve_normal(a, b, contact, self.inverse_psi, cached);
                    }
                }
            } else {
                for (i, c) in contacts.iter().enumerate() {
                    if c.friction.is_some() {
                        in_friction[i] = true;
                    }
                }
            }
            let active = &mut scratch.active;
            active.clear();
            let has_impacts = !impact_keys.is_empty();
            for (i, c) in contacts.iter().enumerate() {
                if !in_friction[i]
                    && (!has_impacts || !impact_keys.contains(&c.key))
                    && if separate_psi_reach {
                        let a = &self.bodies[&c.key.a];
                        let b = &self.bodies[&c.key.b];
                        (!a.fixed && !a.sleeping) || (!b.fixed && !b.sleeping)
                    } else {
                        reachable.contains(&c.key.a) || reachable.contains(&c.key.b)
                    }
                {
                    active.push(i);
                }
            }
            // Positions/orientations and normal responses are invariant over all
            // velocity iterations. Keep the original arithmetic and ordering.
            if self.any_deferred_orientation && (!active.is_empty() || (!impact && !self.joints.is_empty()))
            {
                self.flush_all_deferred_orientations()?;
            }
            let prepared = if active.is_empty() {
                Vec::new()
            } else {
                active
                    .iter()
                    .map(|&i| {
                        let c = &contacts[i];
                        let a = &self.bodies[&c.key.a];
                        let b = &self.bodies[&c.key.b];
                        let ra = a.orientation_basis();
                        let rb = b.orientation_basis();
                        (
                            ra,
                            rb,
                            a.response_at(ra, c.point, c.normal)
                                + b.response_at(rb, c.point, c.normal),
                            f64::from(a.material.friction) * f64::from(b.material.friction),
                            if impact {
                                0.
                            } else {
                                ((c.penetration - 0.01).max(0.) * 0.15 / self.psi).min(5.)
                            },
                        )
                    })
                    .collect::<Vec<_>>()
            };
            let uncoupled = if impact || self.joints.is_empty() {
                Vec::new()
            } else {
                self.joints
                    .values()
                    .filter(|joint| {
                        !joint.is_coupled()
                            && if separate_psi_reach {
                                let a = &self.bodies[&joint.anchors.a];
                                let b = &self.bodies[&joint.anchors.b];
                                (!a.fixed && !a.sleeping) || (!b.fixed && !b.sleeping)
                            } else {
                                reachable.contains(&joint.anchors.a)
                                    || reachable.contains(&joint.anchors.b)
                            }
                    })
                    .cloned()
                    .collect::<Vec<_>>()
            };
            // Iteration order and cache lifetime are explicit. This functional solver
            // has not yet been shown equivalent to IVP's friction-system solver.
            let iterations = if active.is_empty() && uncoupled.is_empty() {
                0
            } else {
                16
            };
            for _ in 0..iterations {
                for (&i, &(ra, rb, denominator, friction, bias)) in active.iter().zip(&prepared) {
                    let c = &mut contacts[i];
                    let a = &self.bodies[&c.key.a];
                    let b = &self.bodies[&c.key.b];
                    if (a.fixed || a.sleeping) && (b.fixed || b.sleeping) {
                        continue;
                    }
                    if denominator < 1e-15 {
                        continue;
                    }
                    let speed = dot(sub(a.speed_at(c.point), b.speed_at(c.point)), c.normal);
                    let next = (c.normal_impulse
                        + (c.target_velocity + bias - speed) / denominator)
                        .max(0.0);
                    let delta = next - c.normal_impulse;
                    c.normal_impulse = next;
                    self.pair_push_at(c.key.a, c.key.b, c.point, scale(c.normal, delta), ra, rb);
                    let a = &self.bodies[&c.key.a];
                    let b = &self.bodies[&c.key.b];
                    let relative = sub(a.speed_at(c.point), b.speed_at(c.point));
                    let tangent = sub(relative, scale(c.normal, dot(relative, c.normal)));
                    let speed = length(tangent);
                    if speed > 1e-10 {
                        let axis = scale(tangent, 1.0 / speed);
                        let inverse =
                            a.response_at(ra, c.point, axis) + b.response_at(rb, c.point, axis);
                        let mut impulse = sub(c.friction_impulse, scale(axis, speed / inverse));
                        let maximum = friction * c.normal_impulse;
                        let magnitude = length(impulse);
                        if magnitude > maximum {
                            impulse = scale(impulse, maximum / magnitude);
                        }
                        self.pair_push_at(
                            c.key.a,
                            c.key.b,
                            c.point,
                            sub(impulse, c.friction_impulse),
                            ra,
                            rb,
                        );
                        c.friction_impulse = impulse;
                    }
                }
                // Joint controllers execute on PSI ticks. A collision event can
                // refresh contacts between ticks, but must not run the controllers
                // again (including joints in completely unrelated islands).
                for constraint in &uncoupled {
                    let joint = &constraint.anchors;
                    let a = self.body(joint.a)?;
                    let b = self.body(joint.b)?;
                    let pa = add(a.position, transform(a.orientation_basis(), joint.anchor_a));
                    let pb = add(b.position, transform(b.orientation_basis(), joint.anchor_b));
                    let error = sub(pa, pb);
                    let axes = if let JointKind::Slider { axis_a } = constraint.kind {
                        tangents(transform(rotation(a.orientation), unit(axis_a))).to_vec()
                    } else {
                        vec![[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]
                    };
                    for axis in axes {
                        let a = self.body(joint.a)?;
                        let b = self.body(joint.b)?;
                        let denominator = a.response(pa, axis) + b.response(pb, axis);
                        if denominator > 1e-15 {
                            let speed = dot(sub(a.speed_at(pa), b.speed_at(pb)), axis);
                            self.anchor_push(
                                joint.a,
                                joint.b,
                                pa,
                                pb,
                                scale(
                                    axis,
                                    -(speed + dot(error, axis) * 0.2 / self.psi) / denominator,
                                ),
                            );
                        }
                    }
                    let a = self.body(joint.a)?;
                    let b = self.body(joint.b)?;
                    let ra = a.orientation_basis();
                    let rb = b.orientation_basis();
                    let (angular_axes, error) = match constraint.kind {
                        JointKind::Ball => (vec![], [0.0; 3]),
                        JointKind::Hinge { axis_a, axis_b } => {
                            let axis = unit(transform(ra, axis_a));
                            (
                                tangents(axis).to_vec(),
                                cross(axis, unit(transform(rb, axis_b))),
                            )
                        }
                        JointKind::Fixed | JointKind::Slider { .. } => {
                            let expected: M = std::array::from_fn(|i| {
                                std::array::from_fn(|j| {
                                    (0..3).map(|k| ra[i][k] * constraint.relative[k][j]).sum()
                                })
                            });
                            let error = (0..3).fold([0.0; 3], |e, i| {
                                add(
                                    e,
                                    scale(
                                        cross(
                                            std::array::from_fn(|j| expected[j][i]),
                                            std::array::from_fn(|j| rb[j][i]),
                                        ),
                                        0.5,
                                    ),
                                )
                            });
                            (
                                vec![[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
                                error,
                            )
                        }
                    };
                    for axis in angular_axes {
                        self.bodies.get_mut(&joint.a).unwrap().ensure_angular_published();
                        self.bodies.get_mut(&joint.b).unwrap().ensure_angular_published();
                        let a = self.body(joint.a)?;
                        let b = self.body(joint.b)?;
                        let denominator = dot(axis, add(a.inertia(axis), b.inertia(axis)));
                        if denominator > 1e-15 {
                            let speed = dot(
                                sub(
                                    b.angular_velocity.map(f64::from),
                                    a.angular_velocity.map(f64::from),
                                ),
                                axis,
                            );
                            let impulse = scale(
                                axis,
                                -(speed + dot(error, axis) * 0.2 / self.psi) / denominator,
                            );
                            for (id, j) in [(joint.b, impulse), (joint.a, scale(impulse, -1.0))] {
                                let body = self.bodies.get_mut(&id).unwrap();
                                if !body.fixed && length(j) > 1e-15 {
                                    let delta = body.inertia(j);
                                    body.angular_velocity = std::array::from_fn(|i| {
                                        (f64::from(body.angular_velocity[i]) + delta[i]) as f32
                                    });
                                    body.sleeping = false;
                                }
                            }
                        }
                    }
                    if let Some((lower, upper)) = constraint.limits {
                        self.bodies.get_mut(&joint.a).unwrap().ensure_angular_published();
                        self.bodies.get_mut(&joint.b).unwrap().ensure_angular_published();
                        let a = self.body(joint.a)?;
                        let b = self.body(joint.b)?;
                        match constraint.kind {
                            JointKind::Slider { axis_a } => {
                                let axis = unit(transform(ra, axis_a));
                                let displacement = dot(sub(pb, pa), axis);
                                let error = displacement - displacement.clamp(lower, upper);
                                let speed = dot(sub(b.speed_at(pb), a.speed_at(pa)), axis);
                                let denominator = a.response(pa, axis) + b.response(pb, axis);
                                if denominator > 1e-15 && error != 0.0 {
                                    self.anchor_push(
                                        joint.a,
                                        joint.b,
                                        pa,
                                        pb,
                                        scale(axis, (speed + error * 0.2 / self.psi) / denominator),
                                    );
                                }
                            }
                            JointKind::Hinge { axis_a, .. } => {
                                let axis = unit(transform(ra, axis_a));
                                let perpendicular = tangents(unit(axis_a))[0];
                                let expected = transform(ra, perpendicular);
                                let actual =
                                    transform(rb, inverse(constraint.relative, perpendicular));
                                let angle =
                                    dot(axis, cross(expected, actual)).atan2(dot(expected, actual));
                                let error = angle - angle.clamp(lower, upper);
                                let speed = dot(
                                    sub(
                                        b.angular_velocity.map(f64::from),
                                        a.angular_velocity.map(f64::from),
                                    ),
                                    axis,
                                );
                                let denominator = dot(axis, add(a.inertia(axis), b.inertia(axis)));
                                if denominator > 1e-15 && error != 0.0 {
                                    let impulse = scale(
                                        axis,
                                        -(speed + error * 0.2 / self.psi) / denominator,
                                    );
                                    for (id, impulse) in
                                        [(joint.b, impulse), (joint.a, scale(impulse, -1.0))]
                                    {
                                        let body = self.bodies.get_mut(&id).unwrap();
                                        if !body.fixed {
                                            let delta = body.inertia(impulse);
                                            body.angular_velocity = std::array::from_fn(|i| {
                                                (f64::from(body.angular_velocity[i]) + delta[i])
                                                    as f32
                                            });
                                            body.sleeping = false;
                                        }
                                    }
                                }
                            }
                            _ => unreachable!("limits validated at insertion"),
                        }
                    }
                }
            }
            self.collisions.extend(
                impacts
                    .drain(..)
                    .filter(|(key, _)| {
                        contacts
                            .iter()
                            .any(|c| c.key == *key && c.normal_impulse > 0.0)
                    })
                    .map(|(_, event)| event),
            );
            Ok(())
        })();
            self.contact_response_scratch = scratch;
            outcome?;
            if let Some(unaffected) = unaffected {
                contacts.extend(unaffected);
            }
            let small_island_retained = island.is_some() && contacts.len() <= 16;
            let retained_fast = self.pending_friction_disconnects.is_empty()
                && contacts.len() + dormant_count == self.contacts.len()
                && contacts.windows(2).all(|p| p[0].key < p[1].key)
                && if small_island_retained {
                    contacts.iter().all(|new| {
                        !friction::broken(new)
                            && self
                                .contacts
                                .get(&new.key)
                                .is_some_and(|old| new.friction.is_some() == old.friction.is_some())
                    })
                } else {
                    let cm_keys = self.contacts.keys_slice();
                    let cm_vals = self.contacts.values_slice();
                    let mut ci = 0usize;
                    let mut ok = true;
                    for new in &contacts {
                        if friction::broken(new) {
                            ok = false;
                            break;
                        }
                        while ci < cm_keys.len() && cm_keys[ci] < new.key {
                            ci += 1;
                        }
                        if ci >= cm_keys.len()
                            || cm_keys[ci] != new.key
                            || new.friction.is_some() != cm_vals[ci].friction.is_some()
                        {
                            ok = false;
                            break;
                        }
                        ci += 1;
                    }
                    ok
                };
            if retained_fast {
                if small_island_retained {
                    for updated in contacts.drain(..) {
                        let key = updated.key;
                        *self.contacts.get_mut(&key).unwrap() = updated;
                    }
                } else {
                    let (cm_keys, cm_vals) = self.contacts.keys_and_values_mut();
                    let mut ci = 0usize;
                    for updated in contacts.drain(..) {
                        let key = updated.key;
                        while cm_keys[ci] < key {
                            ci += 1;
                        }
                        cm_vals[ci] = updated;
                        ci += 1;
                    }
                }
                self.contact_rows = contacts;
                return Ok(true);
            }
            // Fast in-place update when every active (non-dormant) contact before
            // and after belongs to the same single body pair involving a fixed body:
            // skips cloning dormant contacts, transfer/split/merge unit checks,
            // sorting the full contact table, and (when friction pairs are unchanged)
            // rebuilding core_vectors, pair lists, and unit_components.
            let single_fixed_pair_in_place = if separate
                && dormant_count > 0
                && scope.is_none()
                && self.pending_friction_disconnects.is_empty()
            {
                let mut active_pair: Option<(u32, u32)> = None;
                let mut ok = true;
                for &(packed, start, _) in self.contacts.pair_spans() {
                    let key = self.contacts.keys_slice()[start as usize];
                    let (a, b) = ContactMap::unpack_pair(packed);
                    let dormant = match island {
                        Some(_) => outside_island(key),
                        None => {
                            (self.bodies[&a].fixed || self.bodies[&a].sleeping)
                                && (self.bodies[&b].fixed || self.bodies[&b].sleeping)
                        }
                    };
                    if !dormant {
                        if active_pair.is_some()
                            || (!self.bodies[&a].fixed && !self.bodies[&b].fixed)
                        {
                            ok = false;
                            break;
                        }
                        active_pair = Some((a, b));
                    }
                }
                if ok {
                    active_pair.filter(|&pair| contacts.iter().all(|c| (c.key.a, c.key.b) == pair))
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(pair) = single_fixed_pair_in_place {
                contacts.retain(|c| !friction::broken(c));
                if contacts.len() > 1 {
                    contacts.sort_by_key(|c| c.key);
                    let mut w = 0usize;
                    for r in 0..contacts.len() {
                        if w > 0 && contacts[w - 1].key == contacts[r].key {
                            contacts.swap(w - 1, r);
                        } else {
                            if w != r {
                                contacts.swap(w, r);
                            }
                            w += 1;
                        }
                    }
                    contacts.truncate(w);
                }
                let movable_id = if self.bodies[&pair.0].fixed {
                    pair.1
                } else {
                    pair.0
                };
                let old_had_friction = self
                    .contacts
                    .pair_slice(pair)
                    .1
                    .iter()
                    .any(|c| c.friction.is_some());
                let new_has_friction = contacts.iter().any(|c| c.friction.is_some());
                let same_friction_pairs = old_had_friction
                    && new_has_friction
                    && self.contacts.all_have_friction()
                    && self.friction_order.len() == self.contacts.len()
                    && self.friction_pairs.contains(&pair)
                    && self.friction_easing.contains_key(&pair)
                    && self.friction_cores.contains(&movable_id);
                let now = self.clock.time_seconds;
                let bodies = &mut self.bodies;
                let friction_order = &mut self.friction_order;
                let friction_order_dirty = &mut self.friction_order_dirty;
                self.contacts
                    .replace_single_pair_sorted(pair, &mut contacts, |key, removed| {
                        if let Some(previous) = removed {
                            if previous.friction.is_some() {
                                for id in [key.a, key.b] {
                                    bodies
                                        .get_mut(&id)
                                        .unwrap()
                                        .movement
                                        .reset_reference_times(now);
                                }
                            }
                            if same_friction_pairs
                                && let Some(pos) = friction_order.iter().position(|k| *k == key)
                            {
                                friction_order.remove(pos);
                                *friction_order_dirty = true;
                            }
                        } else if same_friction_pairs && !friction_order.contains(&key) {
                            friction_order.insert(0, key);
                            *friction_order_dirty = true;
                        }
                    });
                self.contact_partners.take();
                self.friction_systems.take();
                self.contact_rows = contacts;
                if same_friction_pairs {
                    if !self.transferred_friction_rows.is_empty() {
                        self.transferred_friction_rows.retain(|_, rows| {
                            rows.retain(|key| {
                                self.contacts.get(key).is_some_and(|c| c.friction.is_some())
                            });
                            !rows.is_empty()
                        });
                    }
                    return Ok(true);
                }
            } else {
                let active = contacts.len();
                if dormant_count != 0 {
                    contacts.extend(
                        self.contacts
                            .values()
                            .filter(|c| {
                                outside_island(c.key)
                                    || (island.is_none()
                                        && [c.key.a, c.key.b].iter().all(|id| {
                                            self.bodies[id].fixed || self.bodies[id].sleeping
                                        }))
                            })
                            .cloned(),
                    );
                }
                let prev_all_friction = self.contacts.all_have_friction();
                let new_rows = self.transfer_friction_rows(&contacts);
                self.split_friction_rows(&contacts, impact, scope);
                let mut dynamic_friction_changed = !prev_all_friction;
                let new_links = new_rows
                    .into_iter()
                    .filter(|c| !self.bodies[&c.key.a].fixed && !self.bodies[&c.key.b].fixed)
                    .map(|c| {
                        dynamic_friction_changed = true;
                        let (a, b) = (c.key.a, c.key.b);
                        if let Some((_, reviving)) = grown_contact
                            .into_iter()
                            .find(|(grown, _)| (grown.a, grown.b) == (a, b))
                        {
                            // grow_friction_system protects the waking core's unit
                            // at 0x1001d59b, before the impact can merge the pair.
                            return (if reviving == a { b } else { a }, reviving);
                        }
                        if impact {
                            // The impact revives both participants before protecting
                            // the second unit in the distance query's original order.
                            let first = match (&self.bodies[&a].shape, &self.bodies[&b].shape) {
                                (Shape::Sphere(_), Shape::Sphere(_)) => {
                                    c.friction.as_ref().unwrap().body_id()
                                }
                                (Shape::Sphere(_), _) => a,
                                (_, Shape::Sphere(_)) => b,
                                _ => self.broadphase.pair_owner(a, b).unwrap_or(b),
                            };
                            if first == a { (a, b) } else { (b, a) }
                        } else {
                            // Ordinary contact generation keeps the first unit in
                            // the contact's feature order.
                            let first = c.friction.as_ref().unwrap().body_id();
                            (if first == a { b } else { a }, first)
                        }
                    });
                let new_links_set: BTreeSet<_> = new_links.collect();
                self.merge_contact_units(new_links_set);
                // PSI cleanup follows tangent processing. Impact cleanup expires
                // invalid finite faces immediately, like the retail contact list.
                if active > 1 {
                    contacts[..active].sort_by_key(|c| c.key);
                }
                merge_contact_runs(
                    &mut contacts,
                    active,
                    &mut self.contact_response_scratch.merged_contacts,
                );
                contacts.retain(|c| !friction::broken(c));
                // Deleting a friction point restarts both freeze timers for its
                // partners, even when other contacts in the same system survive.
                let mut surviving = contacts.iter().peekable();

                self.contact_partners.take();
                // The new buffer replaces the entire map below. Read the old
                // rows without compacting them or cloning a shared checkpoint.
                for previous in self.contacts.values() {
                    let key = previous.key;
                    while surviving.peek().is_some_and(|contact| contact.key < key) {
                        surviving.next();
                    }
                    if previous.friction.is_none()
                        || surviving.peek().is_some_and(|contact| contact.key == key)
                    {
                        continue;
                    }
                    if !self.bodies[&key.a].fixed && !self.bodies[&key.b].fixed {
                        dynamic_friction_changed = true;
                        // Only dropping the last point of a dynamic pair removes
                        // the controller and requests a new split.
                        if (self.bodies[&key.a].movement.defer_split
                            || self.bodies[&key.b].movement.defer_split)
                            && !contacts.iter().any(|row| {
                                row.key.a == key.a && row.key.b == key.b && row.friction.is_some()
                            })
                        {
                            self.bodies.get_mut(&key.a).unwrap().movement.defer_split = false;
                            self.bodies.get_mut(&key.b).unwrap().movement.defer_split = false;
                        }
                    }
                    for id in [key.a, key.b] {
                        self.bodies
                            .get_mut(&id)
                            .unwrap()
                            .movement
                            .reset_reference_times(self.clock.time_seconds);
                    }
                }
                if dynamic_friction_changed {
                    self.unit_components.take();
                }
                self.friction_systems.take();
                self.contacts.replace_from_sorted(&mut contacts);
                self.contact_rows = contacts;
            }
            self.refresh_friction_membership();
            Ok(true)
        })();
        if has_impact_bodies {
            self.contact_response_scratch.impact_island = impact_island_buf;
            self.contact_response_scratch.impact_island_pending = impact_pending_buf;
            self.contact_response_scratch.island_spans = island_spans;
        }
        result
    }
    fn refresh_friction_membership(&mut self) {
        self.core_vectors.prune(
            self.contacts.values().filter(|c| c.friction.is_some()),
            &self.bodies,
        );
        let pairs = &mut self.contact_pairs;
        pairs.clear();
        for contact in self.contacts.values().filter(|c| c.friction.is_some()) {
            let pair = (contact.key.a, contact.key.b);
            if pairs.last() != Some(&pair) {
                // ContactKey sorts the body IDs before the feature fields.
                pairs.push(pair);
            }
        }
        let has_pair = |pair: &(u32, u32)| pairs.binary_search(pair).is_ok();
        // Contact systems visit their pair vectors backwards. Removing an
        // empty pair preserves the order of the remaining controllers
        // (0x1000b249–0x1000b255, IVP_U_Vector::remove).
        self.friction_pairs.retain(has_pair);
        if self.friction_pairs.len() != pairs.len() {
            let mut added = pairs
                .iter()
                .filter(|pair| !self.friction_pairs.contains(pair))
                .copied()
                .collect::<Vec<_>>();
            if added.len() > 1 {
                added.sort_by(|a, b| {
                    let created = |pair| {
                        self.contacts
                            .range_pair(pair)
                            .1
                            .iter()
                            .map(|contact| contact.first_seen)
                            .min_by(f64::total_cmp)
                            .unwrap()
                    };
                    created(*a).total_cmp(&created(*b)).then(a.cmp(b))
                });
            }
            for &pair in &added {
                let first = self
                    .contacts
                    .range_pair(pair)
                    .1
                    .iter()
                    .filter(|c| c.friction.is_some())
                    .min_by(|a, b| a.first_seen.total_cmp(&b.first_seen))
                    .unwrap()
                    .friction
                    .as_ref()
                    .unwrap()
                    .body_id();
                self.friction_energy
                    .entry(pair)
                    .or_insert_with(|| friction::PairEnergy::new(first));
            }
            self.friction_pairs.extend(added);
        }
        self.friction_easing.retain(|pair, _| has_pair(pair));
        self.friction_energy.retain(|pair, _| has_pair(pair));
        let prev_order_len = self.friction_order.len();
        self.friction_order
            .retain(|key| self.contacts.contains_key(key));
        if self.friction_order.len() != prev_order_len {
            self.friction_order_dirty = true;
        }
        self.transferred_friction_rows.retain(|_, rows| {
            rows.retain(|key| self.contacts.get(key).is_some_and(|c| c.friction.is_some()));
            !rows.is_empty()
        });
        if self.friction_order_dirty {
            self.friction_order_index.clear();
            for (slot, &key) in self.friction_order.iter().enumerate() {
                self.friction_order_index.insert(key, slot);
            }
            self.friction_order_dirty = false;
        }
        let mut inserted_order = false;
        for contact in self.contacts.values().filter(|c| c.friction.is_some()) {
            if !self.friction_order_index.contains_key(&contact.key) {
                self.friction_order.insert(0, contact.key);
                self.friction_order_index.insert(contact.key, 0);
                inserted_order = true;
            }
        }
        if inserted_order {
            self.friction_order_dirty = true;
        }
        let members = &mut self.contact_members;
        members.clear();
        members.extend(
            pairs
                .iter()
                .flat_map(|&(a, b)| [a, b])
                .filter(|id| !self.bodies[id].fixed),
        );
        members.sort_unstable();
        members.dedup();
        let has_member = |id: &u32| members.binary_search(id).is_ok();
        // Losing the final friction row marks the unit for a controller list
        // rebuild after the current PSI, even when the unit cannot split.
        for id in self.friction_cores.iter().filter(|&&id| !has_member(&id)) {
            self.bodies.get_mut(id).unwrap().rebuild_force_order = true;
            self.any_rebuild_force_order = true;
        }
        self.friction_cores.retain(has_member);
        for &(a, b) in &self.friction_pairs {
            if self.friction_cores.len() == members.len() {
                break;
            }
            if [a, b]
                .into_iter()
                .all(|id| !has_member(&id) || self.friction_cores.contains(&id))
            {
                continue;
            }
            let first = self
                .contacts
                .range_pair((a, b))
                .1
                .iter()
                .find_map(|row| row.friction.as_ref())
                .unwrap()
                .body_id();
            for id in [first, if first == a { b } else { a }] {
                if has_member(&id) && !self.friction_cores.contains(&id) {
                    self.friction_cores.push(id);
                }
            }
        }
        for &pair in pairs.iter() {
            self.friction_easing.entry(pair).or_insert(1);
        }
    }

    pub(super) fn compare_friction_rows(&self, a: &Contact, b: &Contact) -> std::cmp::Ordering {
        let transferred = self.transferred_friction_rows.get(&(a.key.a, a.key.b));
        let rank = |key| transferred.and_then(|keys| keys.iter().position(|&row| row == key));
        rank(a.key)
            .cmp(&rank(b.key))
            .then_with(|| b.first_seen.total_cmp(&a.first_seen))
            .then(a.key.cmp(&b.key))
    }
    pub(super) fn split_friction_rows(
        &mut self,
        contacts: &[Contact],
        impact: bool,
        scope: Option<&BTreeSet<u32>>,
    ) {
        let dynamic = |a, b| !self.bodies[&a].fixed && !self.bodies[&b].fixed;
        let includes = |a, b| scope.is_none_or(|ids| ids.contains(&a) || ids.contains(&b));
        let has_old_dynamic = self.contacts.values().any(|c| {
            c.friction.is_some() && dynamic(c.key.a, c.key.b) && includes(c.key.a, c.key.b)
        });
        if !self.deferred_friction_disconnects.is_empty() {
            // Removing the last point of any pair requests a split
            // (0x1000b24e, 0x1001c49b). Fixed supports do not join the
            // union below, but losing one still wakes the split check
            // on the movable core's system, even during an impact.
            let mut lost_fixed = self
                .contacts
                .values()
                .filter(|c| c.friction.is_some())
                .map(|c| (c.key.a, c.key.b))
                .filter(|&(a, b)| includes(a, b) && !dynamic(a, b))
                .collect::<BTreeSet<_>>();
            for c in contacts {
                if c.friction.is_some() && !friction::broken(c) {
                    lost_fixed.remove(&(c.key.a, c.key.b));
                }
            }
            for (a, b) in lost_fixed {
                let movable = if self.bodies[&a].fixed { b } else { a };
                if let Some(cores) = self.core_vectors.containing(movable) {
                    self.deferred_friction_disconnects
                        .retain(|(id, _)| !cores.contains(id));
                }
            }
            // A deferred link can expire even if no live dynamic pair changed.
            self.unit_components.take();
        }
        if !has_old_dynamic && (impact || self.pending_friction_disconnects.is_empty()) {
            return;
        }
        // Fast check before allocating `BTreeSet`s: build the set of live dynamic
        // pairs with non-broken friction in `contacts` (only dynamic rows).
        let mut live_dynamic = FastSet::<(u32, u32)>::default();
        for c in contacts {
            if c.friction.is_some()
                && !friction::broken(c)
                && dynamic(c.key.a, c.key.b)
            {
                live_dynamic.insert((c.key.a, c.key.b));
            }
        }
        if impact {
            for c in self.contacts.values() {
                if c.friction.is_some() {
                    let pair = (c.key.a, c.key.b);
                    if dynamic(pair.0, pair.1)
                        && includes(pair.0, pair.1)
                        && !live_dynamic.contains(&pair)
                    {
                        self.deferred_friction_disconnects.remove(&pair);
                    self.pending_friction_disconnects.insert(pair);
                    }
                }
            }
            return;
        }
        let any_missing = self.contacts.values().any(|c| {
            c.friction.is_some()
                && dynamic(c.key.a, c.key.b)
                && includes(c.key.a, c.key.b)
                && !live_dynamic.contains(&(c.key.a, c.key.b))
        }) || self
            .pending_friction_disconnects
            .iter()
            .any(|&(a, b)| includes(a, b) && !live_dynamic.contains(&(a, b)));
        if !any_missing {
            self.deferred_friction_disconnects
                .retain(|&(a, b)| !includes(a, b));
            if scope.is_some() {
                self.pending_friction_disconnects
                    .retain(|&(a, b)| !includes(a, b));
            } else {
                self.pending_friction_disconnects.clear();
            }
            return;
        }
        let mut old = self
            .contacts
            .values()
            .filter(|c| c.friction.is_some())
            .map(|c| (c.key.a, c.key.b))
            .filter(|&(a, b)| dynamic(a, b) && includes(a, b))
            .collect::<BTreeSet<_>>();
        let rows = contacts
            .iter()
            .filter(|c| c.friction.is_some() && !friction::broken(c))
            .collect::<Vec<_>>();
        let live = rows
            .iter()
            .map(|c| (c.key.a, c.key.b))
            .collect::<BTreeSet<_>>();
        // Removing a contact marks its friction system for a union-find.
        // IVP_Friction_Sys_Static performs the split only after its PSI
        // pressure solve (0x1001d6dc, 0x1001d71e, 0x1001d72d).
        if impact {
            self.pending_friction_disconnects
                .extend(old.difference(&live).copied());
            return;
        }
        if scope.is_some() {
            old.extend(
                self.pending_friction_disconnects
                    .extract_if(.., |&(a, b)| includes(a, b)),
            );
        } else {
            old.append(&mut self.pending_friction_disconnects);
        }
        let mut deferred = BTreeSet::new();
        if scope.is_some() {
            deferred.extend(
                self.deferred_friction_disconnects
                    .extract_if(.., |&(a, b)| includes(a, b)),
            );
        } else {
            deferred.append(&mut self.deferred_friction_disconnects);
        }
        if old.is_subset(&live) {
            return;
        }
        let linked = live
            .iter()
            .copied()
            .filter(|&(a, b)| dynamic(a, b))
            .collect::<BTreeSet<_>>();
        let before = old.union(&linked).copied().collect::<BTreeSet<_>>();
        let members: BTreeSet<_> = live
            .iter()
            .flat_map(|&(a, b)| [a, b])
            .filter(|id| !self.bodies[id].fixed)
            .collect();
        let mut visited = BTreeSet::new();
        for &(a, _) in old.difference(&linked) {
            if visited.contains(&a) {
                continue;
            }
            let system = friction_component(a, &before);
            visited.extend(system.iter().copied());
            // A system which received disconnected rows can stay intact
            // until another pair is removed. A reunion in the meantime
            // must keep its pair order, history and easing countdown.
            if !deferred.is_empty() && old.difference(&live)
                .filter(|(id, _)| system.contains(id))
                .all(|link| deferred.contains(link))
            {
                for &link in old.difference(&live).filter(|(id, _)| system.contains(id)) {
                    if members.contains(&link.0) && members.contains(&link.1) {
                        self.pending_friction_disconnects.insert(link);
                        self.deferred_friction_disconnects.insert(link);
                    }
                }
                continue;
            }
            let order = system
                .iter()
                .find_map(|&id| self.core_vectors.containing(id))
                .unwrap_or(&self.friction_cores);
            let cores = order
                .iter()
                .copied()
                .filter(|id| system.contains(id) && members.contains(id))
                .collect::<Vec<_>>();
            let mut retained = BTreeSet::new();
            for (index, id) in cores.into_iter().enumerate() {
                if retained.contains(&id) {
                    continue;
                }
                let component = friction_component(id, &linked);
                retained.extend(component.iter().copied());
                if index == 0 {
                    continue;
                }
                self.move_split_friction_rows(&component, &rows, &live);
            }
        }
    }
    pub(super) fn move_split_friction_rows(
        &mut self,
        cores: &BTreeSet<u32>,
        rows: &[&Contact],
        live: &BTreeSet<(u32, u32)>,
    ) {
        self.core_vectors.split(cores, live);
        let mut moved = Vec::new();
        // Splitting transfers whole pair vectors from back to front. Within
        // each pair the transferred rows are prepended to the new system.
        for pair in
            self.friction_pairs.iter().rev().copied().filter(|&(a, b)| {
                live.contains(&(a, b)) && (cores.contains(&a) || cores.contains(&b))
            })
        {
            moved.push(pair);
            let mut pair_rows: Vec<_> =
                rows.iter().filter(|c| (c.key.a, c.key.b) == pair).collect();
            pair_rows.sort_by(|a, b| self.compare_friction_rows(a, b));
            for row in pair_rows {
                self.friction_order.retain(|&key| key != row.key);
                self.friction_order.insert(0, row.key);
                self.friction_order_dirty = true;
            }
        }
        self.friction_pairs.retain(|pair| !moved.contains(pair));
        self.friction_pairs.extend(moved);
        let moved_cores: Vec<_> = self
            .friction_cores
            .iter()
            .rev()
            .copied()
            .filter(|id| cores.contains(id))
            .collect();
        self.friction_cores.retain(|id| !cores.contains(id));
        self.friction_cores.extend(moved_cores);
    }
    pub(super) fn transfer_friction_rows<'a>(
        &mut self,
        contacts: &'a [Contact],
    ) -> Vec<&'a Contact> {
        let previous = &self.contacts;
        let new: Vec<_> = contacts
            .iter()
            .filter(|contact| {
                contact.friction.is_some()
                    && !friction::broken(contact)
                    && !previous.contains_key(&contact.key)
            })
            .collect();
        if !new
            .iter()
            .any(|c| !self.bodies[&c.key.a].fixed && !self.bodies[&c.key.b].fixed)
        {
            return new;
        }

        let mut pairs = self.friction_order.clone();
        let mut merged = false;
        for contact in &new {
            let first = contact.friction.as_ref().unwrap().body_id();
            let second = if first == contact.key.a {
                contact.key.b
            } else {
                contact.key.a
            };
            if !self.bodies[&first].fixed
                && !self.bodies[&second].fixed
                && pairs.iter().any(|k| k.a == first || k.b == first)
                && pairs.iter().any(|k| k.a == second || k.b == second)
            {
                let mut retired = BTreeSet::from([second]);
                loop {
                    let before = retired.len();
                    let links = pairs
                        .iter()
                        .map(|key| (key.a, key.b))
                        .chain(self.pending_friction_disconnects.iter().copied());
                    for (a, b) in links {
                        if !self.bodies[&a].fixed
                            && !self.bodies[&b].fixed
                            && (retired.contains(&a) || retired.contains(&b))
                        {
                            retired.extend([a, b]);
                        }
                    }
                    if retired.len() == before {
                        break;
                    }
                }
                if !retired.contains(&first) {
                    // A transfer rebuilds the retired system's pairs in the
                    // survivor. The pending split bit belongs to the old
                    // system, not to those pairs (0x1001d70f).
                    let deferred = self.deferred_friction_disconnects.len();
                    self.deferred_friction_disconnects.extend(
                        self.pending_friction_disconnects
                            .iter()
                            .copied()
                            .filter(|(a, _)| retired.contains(a)),
                    );
                    if self.deferred_friction_disconnects.len() != deferred {
                        self.unit_components.take();
                    }
                    let moved_cores: Vec<_> = self
                        .friction_cores
                        .iter()
                        .rev()
                        .copied()
                        .filter(|id| retired.contains(id))
                        .collect();
                    self.friction_cores.retain(|id| !retired.contains(id));
                    self.friction_cores.extend(moved_cores);
                    // Fusion appends the retired system's linked list to the
                    // destination pairs. Tangents visit each vector in reverse.
                    let mut transferred = BTreeMap::<_, Vec<_>>::new();
                    let in_retired =
                        |key: &ContactKey| retired.contains(&key.a) || retired.contains(&key.b);
                    let rows = pairs.iter().copied().filter(in_retired).collect::<Vec<_>>();
                    for &key in rows.iter().rev() {
                        transferred.entry((key.a, key.b)).or_default().push(key);
                    }
                    for pair in transferred.keys() {
                        // The retiring system deletes its pair records. The
                        // destination reconstructs them from the moved rows.
                        self.friction_easing.insert(*pair, 1);
                    }
                    let mut added = BTreeSet::new();
                    for row in &rows {
                        let pair = (row.a, row.b);
                        if added.insert(pair) {
                            let first = previous
                                .get(row)
                                .or_else(|| new.iter().copied().find(|c| c.key == *row))
                                .expect("transferred friction row must exist in previous or new contacts")
                                .friction
                                .as_ref()
                                .unwrap()
                                .body_id();
                            self.friction_energy
                                .insert(pair, friction::PairEnergy::new(first));
                            self.friction_pairs.retain(|existing| *existing != pair);
                            self.friction_pairs.push(pair);
                        }
                    }
                    self.transferred_friction_rows.extend(transferred);
                    if !rows.is_empty() {
                        // Each insertion also prepends to the surviving
                        // system's pressure list, reversing the moved run.
                        pairs.retain(|key| !in_retired(key));
                        pairs.splice(..0, rows.into_iter().rev());
                        merged = true;
                    }
                }
            }
            pairs.insert(0, contact.key);
        }
        if merged {
            self.friction_order = pairs;
            self.friction_order_dirty = true;
        }
        new
    }
    pub(super) fn pair_push_at(&mut self, a: u32, b: u32, point: V, impulse: V, ra: M, rb: M) {
        if length(impulse) < 1e-15 {
            return;
        }
        self.bodies.get_mut(&a).unwrap().push_at(ra, point, impulse);
        self.bodies
            .get_mut(&b)
            .unwrap()
            .push_at(rb, point, scale(impulse, -1.));
    }
    pub(super) fn anchor_push(&mut self, a: u32, b: u32, pa: V, pb: V, impulse: V) {
        if length(impulse) < 1e-15 {
            return;
        }
        // Constraint anchors can separate while the position error is being
        // corrected. Each Jacobian and torque uses its body's own anchor;
        // their midpoint creates a fictitious lever arm on both bodies.
        self.bodies.get_mut(&a).unwrap().push(pa, impulse);
        self.bodies
            .get_mut(&b)
            .unwrap()
            .push(pb, scale(impulse, -1.0));
    }
}

fn friction_component(start: u32, pairs: &BTreeSet<(u32, u32)>) -> BTreeSet<u32> {
    let mut cores = BTreeSet::from([start]);
    loop {
        let count = cores.len();
        for &(a, b) in pairs {
            if cores.contains(&a) || cores.contains(&b) {
                cores.extend([a, b]);
            }
        }
        if cores.len() == count {
            return cores;
        }
    }
}

fn tangents(axis: V) -> [V; 2] {
    let helper = if axis[0].abs() < 0.7 {
        [1.0, 0.0, 0.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    let a = unit(cross(axis, helper));
    [a, cross(axis, a)]
}
