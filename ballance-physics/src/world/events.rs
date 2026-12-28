//! Incremental collision event queue, query caches, and continuous sweep scheduling.
use super::collision::CollisionMesh;
use super::math::*;
use super::*;
use crate::numerics::add_single;
use std::collections::{BTreeMap, BinaryHeap};

#[derive(Clone, Copy)]
pub(super) struct ScheduledEvent {
    pub(super) elapsed: f64,
    pub(super) queued: f32,
    pub(super) updated: f64,
    pub(super) priority: u64,
    pub(super) key: ContactKey,
    pub(super) collision: bool,
    /// Unencoded leaf-local queue identity, retained when a compound shape
    /// namespaces the public contact feature number.
    pub(super) poly_query: Option<(polyhedron::LedgePair, u32)>,
}
impl ScheduledEvent {
    pub(super) fn consider(best: &mut Option<Self>, candidate: Self) {
        if best.is_none_or(|best| {
            candidate.queued < best.queued
                || (candidate.queued == best.queued
                    && (candidate.updated > best.updated
                        || (candidate.updated == best.updated
                            && candidate.priority < best.priority)))
        }) {
            *best = Some(candidate);
        }
    }

    pub(super) fn consider_ordered(best: &mut Option<Self>, candidate: Self) {
        if best.is_none_or(|best| {
            candidate.queued < best.queued
                || (candidate.queued == best.queued
                    && (candidate.updated > best.updated
                        || (candidate.updated == best.updated
                            && (candidate.priority < best.priority
                                || (candidate.priority == best.priority
                                    && (candidate.key.a, candidate.key.b)
                                        < (best.key.a, best.key.b))))))
        }) {
            *best = Some(candidate);
        }
    }
}

#[derive(Clone, Copy)]
struct BucketAWindow {
    max_time: f64,
    reuse_queue: bool,
    incremental: bool,
    bp_gen: u64,
    now: f64,
    last_psi: f64,
    last_psi_bits: u64,
    next_psi_bits: u64,
}

struct BucketAScratch<'a, 's> {
    aa: &'a mut Vec<&'s Shape>,
    bb: &'a mut Vec<&'s Shape>,
    rescues: &'a mut Vec<(u32, [f32; 3])>,
    dispatch: Option<&'a mut SurfaceDispatch>,
}

#[derive(Clone, Copy)]
pub(super) struct QueryContext<'a> {
    pub(super) time_seconds: f64,
    pub(super) last_psi_seconds: f64,
    pub(super) psi: f64,
    pub(super) next_psi_nominal: f64,
    pub(super) gravity: [f32; 3],
    pub(super) broadphase: &'a broadphase::Broadphase,
}

#[derive(Clone)]
pub(super) struct QueryCaches {
    pub(super) sphere_compounds: super::CowFastMap<(u32, u32), polyhedron::SphereCompound>,
    pub(super) convex_compounds: super::CowFastMap<(u32, u32), polyhedron::ConvexCompound>,
    pub(super) convex_walks: polyhedron::ConvexWalks,
    pub(super) poly_queue: polyhedron::PolyQueueMap,
    pub(super) invalid_convex: BTreeMap<polyhedron::LedgePair, u64>,
    pub(super) poly_features: polyhedron::PolyFeatureMap,
    pub(super) poly_serial: u64,
    // All convex surfaces share the same exact-list insertion order.
    pub(super) surface_serial: u64,
}

impl Default for QueryCaches {
    fn default() -> Self {
        Self {
            sphere_compounds: Default::default(),
            convex_compounds: Default::default(),
            convex_walks: Default::default(),
            poly_queue: Default::default(),
            invalid_convex: BTreeMap::new(),
            poly_features: Default::default(),
            poly_serial: 1,
            surface_serial: 0,
        }
    }
}

impl QueryCaches {
    #[inline]
    pub(super) fn next_serial(&mut self) -> u64 {
        let serial = self.poly_serial;
        self.poly_serial += 1;
        serial
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct PairEventStamp {
    last_psi: u64,
    next_psi: u64,
    revs: [u64; 2],
    clock_revs: [u64; 2],
    revival: Option<u64>,
}

struct CachedPairSlot {
    aid: u32,
    bid: u32,
    is_compound: bool,
    dirty: bool,
    stamp: PairEventStamp,
    computed_at: f64,
    generation: u64,
    event: Option<(f64, ScheduledEvent)>,
}

#[derive(Clone, Copy)]
struct HeapEntry {
    slot: u32,
    queued: f32,
    updated: f64,
    priority: u64,
    pair: (u32, u32),
    generation: u64,
}

impl HeapEntry {
    #[inline]
    fn from_event(slot: usize, pair: (u32, u32), generation: u64, event: &ScheduledEvent) -> Self {
        Self {
            slot: slot as u32,
            queued: event.queued,
            updated: event.updated,
            priority: event.priority,
            pair,
            generation,
        }
    }
}

impl PartialEq for HeapEntry {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == std::cmp::Ordering::Equal
    }
}
impl Eq for HeapEntry {}
impl PartialOrd for HeapEntry {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for HeapEntry {
    #[inline]
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        other
            .queued
            .total_cmp(&self.queued)
            .then_with(|| self.updated.total_cmp(&other.updated))
            .then_with(|| other.priority.cmp(&self.priority))
            .then_with(|| other.pair.cmp(&self.pair))
            .then_with(|| other.generation.cmp(&self.generation))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct MovingRootKey {
    pub(super) sphere: u32,
    pub(super) body: u32,
    pub(super) mesh_ptr: usize,
    pub(super) feature: u32,
    pub(super) kind: u8,
}

#[derive(Clone, Copy)]
struct MovingRootEntry {
    revs: [u64; 4],
    start_bits: u64,
    extra: u64,
    min_now: f64,
    root: Option<f64>,
}

#[derive(Default)]
pub(super) struct MovingSweepCache {
    psi_bits: (u64, u64),
    entries: FastMap<MovingRootKey, MovingRootEntry>,
}

impl MovingSweepCache {
    #[inline]
    pub(super) fn clear(&mut self) {
        self.psi_bits = (0, 0);
        self.entries.clear();
    }

    #[inline]
    fn sync_psi(&mut self, last_psi_bits: u64, next_psi_bits: u64) {
        if self.psi_bits != (last_psi_bits, next_psi_bits) {
            self.psi_bits = (last_psi_bits, next_psi_bits);
            self.entries.clear();
        }
    }

    #[inline]
    pub(super) fn get_face(
        &self,
        key: &MovingRootKey,
        revs: [u64; 4],
        start_bits: u64,
        extra: u64,
    ) -> Option<Option<f64>> {
        let e = self.entries.get(key)?;
        (e.revs == revs && e.start_bits == start_bits && e.extra == extra).then_some(e.root)
    }

    #[inline]
    pub(super) fn insert_face(
        &mut self,
        key: MovingRootKey,
        revs: [u64; 4],
        start_bits: u64,
        extra: u64,
        root: Option<f64>,
    ) {
        self.entries.insert(
            key,
            MovingRootEntry {
                revs,
                start_bits,
                extra,
                min_now: f64::NEG_INFINITY,
                root,
            },
        );
    }

    #[inline]
    pub(super) fn get_feature(
        &self,
        key: &MovingRootKey,
        revs: [u64; 4],
        start_bits: u64,
        now: f64,
    ) -> Option<Option<f64>> {
        let e = self.entries.get(key)?;
        (e.revs == revs
            && e.start_bits == start_bits
            && now >= e.min_now
            && e.root.is_none_or(|t| t > now))
        .then_some(e.root)
    }

    #[inline]
    pub(super) fn insert_feature(
        &mut self,
        key: MovingRootKey,
        revs: [u64; 4],
        start_bits: u64,
        now: f64,
        root: Option<f64>,
    ) {
        self.entries.insert(
            key,
            MovingRootEntry {
                revs,
                start_bits,
                extra: 0,
                min_now: now,
                root,
            },
        );
    }
}

#[derive(Default)]
pub(super) struct EventQueue {
    active_pairs_gen: u64,
    last_psi_bits: u64,
    next_psi_bits: u64,
    any_dirty: bool,
    cached_pairs: Vec<CachedPairSlot>,
    window_pairs: Vec<(u32, u32)>,
    pair_to_slot: FastMap<(u32, u32), usize>,
    body_to_slots: FastMap<u32, Vec<usize>>,
    dirty_slots: Vec<usize>,
    rescues: Vec<(u32, [f32; 3])>,
    heap: BinaryHeap<HeapEntry>,
    next_generation: u64,
    empty_caches: Option<Box<QueryCaches>>,
    moving_sweep: MovingSweepCache,
}

impl EventQueue {
    pub(super) fn clear(&mut self) {
        self.active_pairs_gen = 0;
        self.last_psi_bits = 0;
        self.next_psi_bits = 0;
        self.any_dirty = false;
        self.cached_pairs.clear();
        self.window_pairs.clear();
        self.pair_to_slot.clear();
        self.body_to_slots.clear();
        self.dirty_slots.clear();
        self.rescues.clear();
        self.heap.clear();
        self.moving_sweep.clear();
    }

    #[inline]
    pub(super) fn mark_dirty(&mut self, a: u32, b: u32) {
        let key = (a.min(b), a.max(b));
        if let Some(&slot) = self.pair_to_slot.get(&key) {
            let entry = &mut self.cached_pairs[slot];
            if !entry.dirty {
                entry.dirty = true;
                self.dirty_slots.push(slot);
            }
            self.any_dirty = true;
        }
    }

    #[inline]
    pub(super) fn mark_body_dirty(&mut self, body_id: u32) {
        if let Some(slots) = self.body_to_slots.get(&body_id) {
            for &slot in slots {
                let entry = &mut self.cached_pairs[slot];
                if !entry.dirty {
                    entry.dirty = true;
                    self.dirty_slots.push(slot);
                }
            }
            self.any_dirty = true;
        }
    }

    #[inline]
    pub(super) fn alloc_generation(&mut self) -> u64 {
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        self.next_generation
    }

    pub(super) fn compact_heap(&mut self) {
        self.heap.clear();
        for (slot_idx, slot) in self.cached_pairs.iter().enumerate() {
            if let Some((_, ref event)) = slot.event {
                self.heap.push(HeapEntry::from_event(
                    slot_idx,
                    (slot.aid, slot.bid),
                    slot.generation,
                    event,
                ));
            }
        }
    }
}

// Due hull callbacks from all fixed surfaces attached to one moving
// convex body compete for the same slots, just as for a sphere. The
// initial sweep refreshes exact contacts and queues the next listener
// on each surface. Subsequent sweeps only drain those listeners.
#[derive(Default)]
struct SurfaceDispatch {
    bodies: Vec<(u32, mindist::HullDispatch)>,
    cursor: usize,
}

impl SurfaceDispatch {
    fn queue(
        &mut self,
        id: u32,
        broadphase: &broadphase::Broadphase,
    ) -> &mut mindist::HullDispatch {
        let index = self
            .bodies
            .iter()
            .position(|(body, _)| *body == id)
            .unwrap_or_else(|| {
                let overlap = broadphase.overlap_dispatch(id);
                self.bodies.push((id, mindist::HullDispatch::new(overlap)));
                self.bodies.len() - 1
            });
        &mut self.bodies[index].1
    }

    fn next_pair(&mut self) -> Option<(u32, u32)> {
        while let Some((id, dispatch)) = self.bodies.get_mut(self.cursor) {
            if let Some(mesh) = dispatch.next_mesh() {
                let id = *id;
                return Some((id.min(mesh), id.max(mesh)));
            }
            self.cursor += 1;
        }
        None
    }

    fn finish(self, broadphase: &mut broadphase::Broadphase) {
        for (id, dispatch) in self.bodies {
            broadphase.finish_overlap_dispatch(id, dispatch.overlap_pending());
        }
    }
}

impl PhysicsWorld {
    pub(super) fn query_context(&self) -> QueryContext<'_> {
        QueryContext {
            time_seconds: self.clock.time_seconds,
            last_psi_seconds: self.clock.last_psi_seconds,
            psi: self.psi,
            next_psi_nominal: self.next_psi_nominal,
            gravity: self.gravity,
            broadphase: &self.broadphase,
        }
    }
    /// Share the prepared inertia factors associated with the loaded resources.
    pub(super) fn sync_event_queue(&mut self) {
        let bp_gen = self.broadphase.active_pairs_gen();
        let old_slots = std::mem::take(&mut self.event_queue.cached_pairs);
        let mut new_slots = Vec::with_capacity(old_slots.len().max(16));
        self.event_queue.window_pairs.clear();
        self.event_queue.pair_to_slot.clear();
        for slots in self.event_queue.body_to_slots.values_mut() {
            slots.clear();
        }
        self.event_queue.dirty_slots.clear();

        fn has_sphere(shape: &Shape) -> bool {
            match shape {
                Shape::Sphere(_) => true,
                Shape::Compound(parts) => parts.iter().any(has_sphere),
                _ => false,
            }
        }
        let swept = |body: &Body| {
            matches!(
                body.shape,
                Shape::Sphere(_) | Shape::Compound(_) | Shape::Convex(_)
            )
        };

        let mut old_iter = old_slots.into_iter().peekable();
        for (aid, bid) in self.broadphase.active_pairs() {
            let a = &self.bodies[&aid];
            let b = &self.bodies[&bid];
            if !a.collision_enabled || !b.collision_enabled || !(swept(a) || swept(b)) {
                continue;
            }
            if (a.fixed || a.sleeping) && (b.fixed || b.sleeping) {
                continue;
            }
            if !a.group.is_empty() && a.group == b.group {
                continue;
            }
            let is_compound =
                matches!(a.shape, Shape::Compound(_)) || matches!(b.shape, Shape::Compound(_));
            let is_bucket_a = if is_compound {
                !has_sphere(&a.shape) && !has_sphere(&b.shape)
            } else {
                matches!(
                    (&a.shape, &b.shape),
                    (Shape::Sphere(_), Shape::Sphere(_))
                        | (Shape::Convex(_), Shape::Convex(_) | Shape::TriangleMesh(_))
                        | (Shape::TriangleMesh(_), Shape::Convex(_))
                )
            };
            if !is_bucket_a {
                self.event_queue.window_pairs.push((aid, bid));
                continue;
            }
            let revival = self.broadphase.pair_revived_at(aid, bid).map(f64::to_bits);
            while old_iter.peek().is_some_and(|s| (s.aid, s.bid) < (aid, bid)) {
                old_iter.next();
            }
            let slot = if old_iter
                .peek()
                .is_some_and(|s| (s.aid, s.bid) == (aid, bid) && s.is_compound == is_compound)
            {
                let mut reused = old_iter.next().unwrap();
                if reused.stamp.revival != revival
                    || reused.stamp.revs != [a.query_revision, b.query_revision]
                    || reused.stamp.clock_revs != [a.clock_revision, b.clock_revision]
                {
                    reused.dirty = true;
                }
                reused
            } else {
                CachedPairSlot {
                    aid,
                    bid,
                    is_compound,
                    dirty: true,
                    stamp: PairEventStamp {
                        revival,
                        ..Default::default()
                    },
                    computed_at: f64::NEG_INFINITY,
                    generation: 0,
                    event: None,
                }
            };
            let slot_idx = new_slots.len();
            if slot.dirty {
                self.event_queue.any_dirty = true;
                self.event_queue.dirty_slots.push(slot_idx);
            }
            self.event_queue.pair_to_slot.insert((aid, bid), slot_idx);
            self.event_queue
                .body_to_slots
                .entry(aid)
                .or_default()
                .push(slot_idx);
            self.event_queue
                .body_to_slots
                .entry(bid)
                .or_default()
                .push(slot_idx);
            new_slots.push(slot);
        }
        self.event_queue.cached_pairs = new_slots;
        self.event_queue.active_pairs_gen = bp_gen;
        self.event_queue.compact_heap();
    }

    fn evaluate_bucket_a_pair<'s>(
        ctx: QueryContext<'_>,
        caches: &mut QueryCaches,
        [a, b]: [&'s Body; 2],
        is_compound: bool,
        scratch: &mut BucketAScratch<'_, 's>,
    ) -> Option<ScheduledEvent> {
        let BucketAScratch {
            aa,
            bb,
            rescues,
            dispatch,
        } = scratch;
        let dispatch = dispatch.as_deref_mut();
        if !is_compound {
            return match (&a.shape, &b.shape) {
                (Shape::Sphere(ra), Shape::Sphere(rb)) => polyhedron::sweep_spheres(
                    ctx,
                    caches,
                    a,
                    b,
                    *ra as f32 + *rb as f32,
                    f64::INFINITY,
                ),
                (Shape::Convex(hull), Shape::TriangleMesh(surface)) => {
                    let queue = dispatch
                        .filter(|_| b.fixed)
                        .map(|batch| batch.queue(a.id, ctx.broadphase));
                    polyhedron::sweep(
                        ctx,
                        caches,
                        mindist::SurfacePair {
                            a,
                            hull,
                            b,
                            surface,
                        },
                        f64::INFINITY,
                        rescues,
                        queue,
                    )
                }
                (Shape::TriangleMesh(surface), Shape::Convex(hull)) => {
                    let queue = dispatch
                        .filter(|_| a.fixed)
                        .map(|batch| batch.queue(b.id, ctx.broadphase));
                    polyhedron::sweep(
                        ctx,
                        caches,
                        mindist::SurfacePair {
                            a: b,
                            hull,
                            b: a,
                            surface,
                        },
                        f64::INFINITY,
                        rescues,
                        queue,
                    )
                }
                (Shape::Convex(hull_a), Shape::Convex(hull_b)) => {
                    polyhedron::sweep_convex(ctx, caches, a, hull_a, b, hull_b, f64::INFINITY)
                }
                _ => None,
            };
        }
        aa.clear();
        bb.clear();
        a.shape.leaves(aa);
        b.shape.leaves(bb);
        let stride = aa
            .iter()
            .chain(bb.iter())
            .map(|s| match s {
                Shape::TriangleMesh(m) | Shape::Convex(m) => m.triangle_count() as u64 + 1,
                _ => 1,
            })
            .max()
            .unwrap_or(1);
        let convex_pair = aa
            .iter()
            .chain(bb.iter())
            .all(|leaf| matches!(leaf, Shape::Convex(_)));
        let admitted_pairs = if convex_pair {
            let pairs = if let Some(w) = caches.convex_compounds.get(&(a.id, b.id))
                && w.is_current(ctx, a, b)
            {
                std::sync::Arc::clone(&w.pairs)
            } else {
                let watcher = caches.convex_compounds.entry_or_default((a.id, b.id));
                watcher.update(
                    ctx,
                    &mut caches.poly_queue,
                    &mut caches.poly_features,
                    &mut caches.invalid_convex,
                    a,
                    b,
                    [aa.as_slice(), bb.as_slice()],
                );
                std::sync::Arc::clone(&watcher.pairs)
            };
            if pairs.is_empty() {
                return None;
            }
            Some(pairs)
        } else {
            None
        };
        let ledge_index = |body: &Body, slot: usize| {
            if convex_pair && !body.convex_ledge_order.is_empty() {
                body.convex_ledge_order[body.convex_ledge_order.len() - 1 - slot]
            } else {
                slot
            }
        };
        let mut pair_best = None;
        for i in (0..aa.len()).map(|i| ledge_index(a, i)) {
            if let Some(ref admitted) = admitted_pairs
                && admitted
                    .range(polyhedron::LedgePair::leaf_range_a([a.id, b.id], aa[i]))
                    .next()
                    .is_none()
            {
                continue;
            }
            for j in (0..bb.len()).map(|j| ledge_index(b, j)) {
                if let Some(ref admitted) = admitted_pairs {
                    let pair = polyhedron::LedgePair::from_leaves([a.id, b.id], [aa[i], bb[j]]);
                    if !admitted.contains(&pair) {
                        continue;
                    }
                    if let Some(cached) = polyhedron::cached_terminal_event(
                        ctx,
                        &caches.poly_queue,
                        a,
                        b,
                        pair,
                        f64::INFINITY,
                    ) {
                        if let Some(mut event) = cached {
                            event.key.feature += (i * bb.len() + j) as u64 * stride;
                            ScheduledEvent::consider(&mut pair_best, event);
                        }
                        continue;
                    }
                } else {
                    let oriented = match (aa[i], bb[j]) {
                        (Shape::Convex(_), Shape::TriangleMesh(_)) => Some((a, b, [aa[i], bb[j]])),
                        (Shape::TriangleMesh(_), Shape::Convex(_)) => Some((b, a, [bb[j], aa[i]])),
                        _ => None,
                    };
                    if let Some((hull, mesh, leaves)) = oriented {
                        let pair = polyhedron::LedgePair::from_leaves([hull.id, mesh.id], leaves);
                        if let Some(cached) = polyhedron::cached_surface_event(
                            ctx,
                            &caches.poly_queue,
                            hull,
                            mesh,
                            pair,
                            f64::INFINITY,
                        ) {
                            if let Some(mut event) = cached {
                                event.key.feature += (i * bb.len() + j) as u64 * stride;
                                ScheduledEvent::consider(&mut pair_best, event);
                            }
                            continue;
                        }
                    }
                }
                let candidate = match (aa[i], bb[j]) {
                    (Shape::Convex(hull), Shape::TriangleMesh(surface)) => polyhedron::sweep(
                        ctx,
                        caches,
                        mindist::SurfacePair {
                            a,
                            hull,
                            b,
                            surface,
                        },
                        f64::INFINITY,
                        rescues,
                        None,
                    ),
                    (Shape::TriangleMesh(surface), Shape::Convex(hull)) => polyhedron::sweep(
                        ctx,
                        caches,
                        mindist::SurfacePair {
                            a: b,
                            hull,
                            b: a,
                            surface,
                        },
                        f64::INFINITY,
                        rescues,
                        None,
                    ),
                    (Shape::Convex(hull_a), Shape::Convex(hull_b)) => {
                        polyhedron::sweep_convex(ctx, caches, a, hull_a, b, hull_b, f64::INFINITY)
                    }
                    _ => None,
                };
                if let Some(mut candidate) = candidate {
                    candidate.key.feature += (i * bb.len() + j) as u64 * stride;
                    ScheduledEvent::consider(&mut pair_best, candidate);
                }
            }
        }
        pair_best
    }

    #[cfg(test)]
    pub(super) fn first_event(&mut self, max_time: f64) -> Option<ScheduledEvent> {
        self.first_event_in_window(max_time, false, false)
    }
    #[inline(never)]
    fn first_event_bucket_a(
        &mut self,
        window: BucketAWindow,
        best: &mut Option<ScheduledEvent>,
        rescues: &mut Vec<(u32, [f32; 3])>,
    ) {
        let BucketAWindow {
            max_time,
            reuse_queue,
            incremental,
            bp_gen,
            now,
            last_psi,
            last_psi_bits,
            next_psi_bits,
        } = window;
        let mut aa = Vec::new();
        let mut bb = Vec::new();

        let fast_reuse = reuse_queue
            && self.event_queue.active_pairs_gen == bp_gen
            && !self.event_queue.any_dirty
            && self.event_queue.last_psi_bits == last_psi_bits
            && self.event_queue.next_psi_bits == next_psi_bits;

        if !fast_reuse {
            let bp_changed = self.event_queue.active_pairs_gen != bp_gen;
            if bp_changed {
                self.sync_event_queue();
            }
            let psi_changed = self.event_queue.last_psi_bits != last_psi_bits
                || self.event_queue.next_psi_bits != next_psi_bits;
            let same_psi_window = incremental && !psi_changed;
            let ctx = QueryContext {
                time_seconds: now,
                last_psi_seconds: last_psi,
                psi: self.psi,
                next_psi_nominal: self.next_psi_nominal,
                gravity: self.gravity,
                broadphase: &self.broadphase,
            };
            let bodies = &self.bodies;
            let caches = &mut self.caches;
            let eq = &mut self.event_queue;
            if psi_changed {
                eq.heap.clear();
            }
            let mut dirty_slots = std::mem::take(&mut eq.dirty_slots);
            let slot_count = if same_psi_window {
                dirty_slots.len()
            } else {
                dirty_slots.clear();
                eq.cached_pairs.len()
            };
            let mut dispatch = SurfaceDispatch::default();
            for &(id, key) in &ctx.broadphase.terminal_slots {
                dispatch.queue(id, ctx.broadphase).reserve_terminal(key);
            }
            let mut slots = (0..slot_count).map(|idx| {
                if same_psi_window {
                    dirty_slots[idx]
                } else {
                    idx
                }
            });
            loop {
                let (slot_idx, resuming) = if let Some(idx) = slots.next() {
                    (idx, false)
                } else if let Some(pair) = dispatch.next_pair() {
                    (eq.pair_to_slot[&pair], true)
                } else {
                    break;
                };
                let (aid, bid, is_compound) = {
                    let slot = &eq.cached_pairs[slot_idx];
                    (slot.aid, slot.bid, slot.is_compound)
                };
                let a = &bodies[&aid];
                let b = &bodies[&bid];
                if !a.collision_enabled
                    || !b.collision_enabled
                    || ((a.fixed || a.sleeping) && (b.fixed || b.sleeping))
                {
                    let slot = &mut eq.cached_pairs[slot_idx];
                    slot.dirty = false;
                    if slot.event.is_some() {
                        eq.next_generation = eq.next_generation.wrapping_add(1).max(1);
                        let generation = eq.next_generation;
                        slot.event = None;
                        slot.generation = generation;
                    }
                    continue;
                }
                let is_clean = !resuming && !psi_changed && {
                    let slot = &eq.cached_pairs[slot_idx];
                    !slot.dirty
                        && slot.stamp.last_psi == last_psi_bits
                        && slot.stamp.next_psi == next_psi_bits
                        && slot.stamp.revs == [a.query_revision, b.query_revision]
                        && slot.stamp.clock_revs == [a.clock_revision, b.clock_revision]
                        && now >= slot.computed_at
                        && slot.event.is_none_or(|(abs_time, _)| abs_time >= now)
                };
                if is_clean {
                    continue;
                }
                let mut scratch = BucketAScratch {
                    aa: &mut aa,
                    bb: &mut bb,
                    rescues,
                    dispatch: Some(&mut dispatch),
                };
                let event =
                    Self::evaluate_bucket_a_pair(ctx, caches, [a, b], is_compound, &mut scratch);
                let revival = ctx.broadphase.pair_revived_at(aid, bid).map(f64::to_bits);
                eq.next_generation = eq.next_generation.wrapping_add(1).max(1);
                let generation = eq.next_generation;
                let entry_event = event.map(|e| (last_psi + f64::from(e.queued), e));
                let slot = &mut eq.cached_pairs[slot_idx];
                slot.stamp = PairEventStamp {
                    last_psi: last_psi_bits,
                    next_psi: next_psi_bits,
                    revs: [a.query_revision, b.query_revision],
                    clock_revs: [a.clock_revision, b.clock_revision],
                    revival,
                };
                slot.computed_at = now;
                slot.dirty = false;
                slot.generation = generation;
                slot.event = entry_event;
                if let Some((_, ref e)) = entry_event {
                    eq.heap
                        .push(HeapEntry::from_event(slot_idx, (aid, bid), generation, e));
                }
            }
            dispatch.finish(&mut self.broadphase);
            dirty_slots.clear();
            eq.dirty_slots = dirty_slots;
            eq.any_dirty = false;
            eq.last_psi_bits = last_psi_bits;
            eq.next_psi_bits = next_psi_bits;
            if eq.heap.len() > eq.cached_pairs.len() * 4 + 64 {
                eq.compact_heap();
            }
        }

        // Peek min-heap for best Bucket A event in [now, now + max_time].
        loop {
            let Some(&top) = self.event_queue.heap.peek() else {
                break;
            };
            let slot_idx = top.slot as usize;
            let Some((abs_time, top_event)) = self
                .event_queue
                .cached_pairs
                .get(slot_idx)
                .filter(|s| s.generation == top.generation)
                .and_then(|s| s.event)
            else {
                self.event_queue.heap.pop();
                continue;
            };
            if abs_time < now {
                self.event_queue.heap.pop();
                let ctx = QueryContext {
                    time_seconds: now,
                    last_psi_seconds: last_psi,
                    psi: self.psi,
                    next_psi_nominal: self.next_psi_nominal,
                    gravity: self.gravity,
                    broadphase: &self.broadphase,
                };
                let (aid, bid, is_compound) = {
                    let s = &self.event_queue.cached_pairs[slot_idx];
                    (s.aid, s.bid, s.is_compound)
                };
                let a = &self.bodies[&aid];
                let b = &self.bodies[&bid];
                let mut scratch = BucketAScratch {
                    aa: &mut aa,
                    bb: &mut bb,
                    rescues,
                    dispatch: None,
                };
                let event = Self::evaluate_bucket_a_pair(
                    ctx,
                    &mut self.caches,
                    [a, b],
                    is_compound,
                    &mut scratch,
                );
                let generation = self.event_queue.alloc_generation();
                let entry_event = event.map(|e| (last_psi + f64::from(e.queued), e));
                let slot = &mut self.event_queue.cached_pairs[slot_idx];
                slot.computed_at = now;
                slot.dirty = false;
                slot.generation = generation;
                slot.event = entry_event;
                if let Some((_, ref e)) = entry_event {
                    self.event_queue
                        .heap
                        .push(HeapEntry::from_event(slot_idx, (aid, bid), generation, e));
                }
                continue;
            }
            let elapsed = abs_time - now;
            if elapsed <= max_time {
                let mut event = top_event;
                event.elapsed = elapsed;
                ScheduledEvent::consider_ordered(best, event);
            }
            break;
        }
    }

    // Queries borrow the world immutably while updating its detached caches.
    // Reuse a single empty placeholder and swap pointers, even for compound pairs.
    #[inline]
    pub(super) fn with_query_caches<R>(
        &mut self,
        f: impl FnOnce(&Self, &mut QueryCaches) -> R,
    ) -> R {
        let mut caches = self.event_queue.empty_caches.take().unwrap_or_default();
        std::mem::swap(&mut self.caches, &mut caches);
        let result = f(self, &mut caches);
        std::mem::swap(&mut self.caches, &mut caches);
        self.event_queue.empty_caches = Some(caches);
        result
    }

    #[inline(never)]
    fn eval_compound_window_pair(
        &mut self,
        aid: u32,
        bid: u32,
        max_time: f64,
        last_psi_bits: u64,
        next_psi_bits: u64,
        rescues: &mut Vec<(u32, [f32; 3])>,
        best: &mut Option<ScheduledEvent>,
    ) {
        self.event_queue
            .moving_sweep
            .sync_psi(last_psi_bits, next_psi_bits);
        let mut moving_sweep = std::mem::take(&mut self.event_queue.moving_sweep);
        self.with_query_caches(|world, caches| {
            let a = &world.bodies[&aid];
            let b = &world.bodies[&bid];
            let mut aa = Vec::new();
            let mut bb = Vec::new();
            a.shape.leaves(&mut aa);
            b.shape.leaves(&mut bb);
            let ctx = world.query_context();
            let sphere_and_compound = match (&a.shape, &b.shape) {
                (Shape::Sphere(_), Shape::Compound(_)) => Some((a, b, &bb)),
                (Shape::Compound(_), Shape::Sphere(_)) => Some((b, a, &aa)),
                _ => None,
            };
            if let Some((sphere, compound, leaves)) = sphere_and_compound {
                if !caches
                    .sphere_compounds
                    .get(&(sphere.id, compound.id))
                    .is_some_and(|q| q.is_current(ctx, sphere, compound))
                {
                    caches
                        .sphere_compounds
                        .entry_or_default((sphere.id, compound.id))
                        .update(ctx, &mut caches.poly_serial, sphere, compound, leaves);
                }
            }
            let stride = aa
                .iter()
                .chain(&bb)
                .map(|s| match s {
                    Shape::TriangleMesh(m) | Shape::Convex(m) => m.triangle_count() as u64 + 1,
                    _ => 1,
                })
                .max()
                .unwrap_or(1);
            let mut pair_best = None;
            for i in 0..aa.len() {
                for j in 0..bb.len() {
                    if let Some(mut candidate) = world.leaf_event(
                        caches,
                        a,
                        aa[i],
                        b,
                        bb[j],
                        max_time,
                        rescues,
                        &mut moving_sweep,
                    ) {
                        candidate.key.feature += (i * bb.len() + j) as u64 * stride;
                        ScheduledEvent::consider(&mut pair_best, candidate);
                    }
                }
            }
            if let Some(candidate) = pair_best {
                ScheduledEvent::consider_ordered(best, candidate);
            }
        });
        self.event_queue.moving_sweep = moving_sweep;
    }

    #[inline(never)]
    fn eval_dynamic_window_pair(
        &mut self,
        aid: u32,
        bid: u32,
        max_time: f64,
        last_psi_bits: u64,
        next_psi_bits: u64,
        rescues: &mut Vec<(u32, [f32; 3])>,
    ) -> Option<ScheduledEvent> {
        self.event_queue
            .moving_sweep
            .sync_psi(last_psi_bits, next_psi_bits);
        let mut moving_sweep = std::mem::take(&mut self.event_queue.moving_sweep);
        let candidate = self.with_query_caches(|world, caches| {
            let a = &world.bodies[&aid];
            let b = &world.bodies[&bid];
            world.leaf_event(
                caches,
                a,
                &a.shape,
                b,
                &b.shape,
                max_time,
                rescues,
                &mut moving_sweep,
            )
        });
        self.event_queue.moving_sweep = moving_sweep;
        candidate
    }

    #[cold]
    #[inline(never)]
    fn apply_event_rescues(&mut self, rescues: &mut Vec<(u32, [f32; 3])>) {
        // async_add_speed_object_ws (0x1000a350) queues the correction
        // separately from the core's current interpolation velocity.
        for (id, delta) in rescues.drain(..) {
            let pending = &mut self
                .bodies
                .get_mut(&id)
                .unwrap()
                .motion
                .impact_velocity_change;
            for (value, change) in pending.iter_mut().zip(delta) {
                *value = add_single(*value, change);
            }
        }
    }

    pub(super) fn first_event_in_window(
        &mut self,
        max_time: f64,
        reuse_queue: bool,
        incremental: bool,
    ) -> Option<ScheduledEvent> {
        #[cfg(feature = "physics-profile")]
        let _span = profiling::span(profiling::Component::FirstEvent);
        let mut best = None::<ScheduledEvent>;
        let now = self.clock.time_seconds;
        let last_psi = self.clock.last_psi_seconds;
        let last_psi_bits = last_psi.to_bits();
        let next_psi_bits = self.next_psi_nominal.to_bits();
        let bp_gen = self.broadphase.active_pairs_gen();

        let mut rescues = std::mem::take(&mut self.event_queue.rescues);
        rescues.clear();

        if self.event_queue.active_pairs_gen != bp_gen || !self.event_queue.cached_pairs.is_empty()
        {
            self.first_event_bucket_a(
                BucketAWindow {
                    max_time,
                    reuse_queue,
                    incremental,
                    bp_gen,
                    now,
                    last_psi,
                    last_psi_bits,
                    next_psi_bits,
                },
                &mut best,
                &mut rescues,
            );
        } else {
            self.event_queue.any_dirty = false;
            self.event_queue.last_psi_bits = last_psi_bits;
            self.event_queue.next_psi_bits = next_psi_bits;
        }

        // Evaluate Bucket B (window-dependent sphere-mesh / sphere-convex / sphere-compound pairs).
        let window_count = self.event_queue.window_pairs.len();
        if window_count > 0 {
            let clock = ccd::SweepClock {
                time_seconds: now,
                last_psi_seconds: last_psi,
                psi: self.psi,
                next_psi_nominal: self.next_psi_nominal,
            };
            for idx in 0..window_count {
                let (aid, bid) = self.event_queue.window_pairs[idx];
                let a = &self.bodies[&aid];
                let b = &self.bodies[&bid];
                if !a.collision_enabled
                    || !b.collision_enabled
                    || ((a.fixed || a.sleeping) && (b.fixed || b.sleeping))
                {
                    continue;
                }
                if matches!(a.shape, Shape::Compound(_)) || matches!(b.shape, Shape::Compound(_)) {
                    self.eval_compound_window_pair(
                        aid,
                        bid,
                        max_time,
                        last_psi_bits,
                        next_psi_bits,
                        &mut rescues,
                        &mut best,
                    );
                    continue;
                }
                let candidate = if matches!(
                    (&a.shape, &b.shape),
                    (Shape::Sphere(_), Shape::TriangleMesh(_))
                ) && b.fixed
                    && a.center_offset == [0.; 3]
                {
                    let mut pair_best = None;
                    let stamp = exact_sweep_stamp(clock, a, b);
                    let mut need_rebuild = false;
                    if let Some(queries) = self.sphere_queries.get(&(aid, bid))
                        && !queries.exact.is_empty()
                    {
                        if queries.sweep_cache.valid && queries.sweep_cache.stamp == stamp {
                            if !queries.sweep_cache.active_indices.is_empty() {
                                exact_sphere_mesh_sweep_readonly(
                                    clock,
                                    a,
                                    b,
                                    queries,
                                    max_time,
                                    &mut pair_best,
                                );
                            }
                        } else {
                            need_rebuild = true;
                        }
                    }
                    if need_rebuild
                        && let Some(queries) = self.sphere_queries.get_mut(&(aid, bid))
                    {
                        exact_sphere_mesh_sweep(clock, a, b, queries, max_time, &mut pair_best);
                    }
                    pair_best
                } else if matches!(
                    (&a.shape, &b.shape),
                    (Shape::TriangleMesh(_), Shape::Sphere(_))
                ) && a.fixed
                    && b.center_offset == [0.; 3]
                {
                    let mut pair_best = None;
                    let stamp = exact_sweep_stamp(clock, b, a);
                    let mut need_rebuild = false;
                    if let Some(queries) = self.sphere_queries.get(&(bid, aid))
                        && !queries.exact.is_empty()
                    {
                        if queries.sweep_cache.valid && queries.sweep_cache.stamp == stamp {
                            if !queries.sweep_cache.active_indices.is_empty() {
                                exact_sphere_mesh_sweep_readonly(
                                    clock,
                                    b,
                                    a,
                                    queries,
                                    max_time,
                                    &mut pair_best,
                                );
                            }
                        } else {
                            need_rebuild = true;
                        }
                    }
                    if need_rebuild
                        && let Some(queries) = self.sphere_queries.get_mut(&(bid, aid))
                    {
                        exact_sphere_mesh_sweep(clock, b, a, queries, max_time, &mut pair_best);
                    }
                    pair_best
                } else {
                    self.eval_dynamic_window_pair(
                        aid,
                        bid,
                        max_time,
                        last_psi_bits,
                        next_psi_bits,
                        &mut rescues,
                    )
                };
                if let Some(candidate) =
                    candidate.filter(|e| e.elapsed >= 0. && e.elapsed <= max_time)
                {
                    ScheduledEvent::consider_ordered(&mut best, candidate);
                }
            }
        }
        if !rescues.is_empty() {
            self.apply_event_rescues(&mut rescues);
        }
        self.event_queue.rescues = rescues;
        best
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) fn leaf_event(
        &self,
        caches: &mut QueryCaches,
        a: &Body,
        a_shape: &Shape,
        b: &Body,
        b_shape: &Shape,
        time: f64,
        rescues: &mut Vec<(u32, [f32; 3])>,
        moving_sweep: &mut MovingSweepCache,
    ) -> Option<ScheduledEvent> {
        let velocity = |b: &Body| {
            if b.sleeping {
                [0.0; 3]
            } else {
                b.velocity.map(f64::from)
            }
        };
        let va = velocity(a);
        let vb = velocity(b);
        let mut best = None;
        let ctx = self.query_context();
        match (a_shape, b_shape) {
            (Shape::Sphere(ra), Shape::Sphere(rb)) => {
                best = polyhedron::sweep_spheres(ctx, caches, a, b, *ra as f32 + *rb as f32, time);
            }
            (Shape::Sphere(r), Shape::Convex(m) | Shape::TriangleMesh(m)) => mesh_sweep(
                a,
                a_shape,
                sub(va, vb),
                *r + COLLISION_DISTANCE,
                b,
                b_shape,
                m,
                time,
                &mut best,
                self,
                caches,
                moving_sweep,
            ),
            (Shape::Convex(m) | Shape::TriangleMesh(m), Shape::Sphere(r)) => mesh_sweep(
                b,
                b_shape,
                sub(vb, va),
                *r + COLLISION_DISTANCE,
                a,
                a_shape,
                m,
                time,
                &mut best,
                self,
                caches,
                moving_sweep,
            ),
            (Shape::Convex(hull), Shape::TriangleMesh(surface)) => {
                best = polyhedron::sweep(
                    ctx,
                    caches,
                    mindist::SurfacePair {
                        a,
                        hull,
                        b,
                        surface,
                    },
                    time,
                    rescues,
                    None,
                )
            }
            (Shape::TriangleMesh(surface), Shape::Convex(hull)) => {
                best = polyhedron::sweep(
                    ctx,
                    caches,
                    mindist::SurfacePair {
                        a: b,
                        hull,
                        b: a,
                        surface,
                    },
                    time,
                    rescues,
                    None,
                )
            }
            (Shape::Convex(hull_a), Shape::Convex(hull_b)) => {
                best = polyhedron::sweep_convex(ctx, caches, a, hull_a, b, hull_b, time)
            }
            _ => (),
        }
        best
    }
    pub(super) fn append_leaf_contacts(
        &self,
        scan: &mut contacts::ContactScanCtx<'_>,
        (a, a_shape): (&Body, &Shape),
        (b, b_shape): (&Body, &Shape),
        feature_offset: u64,
    ) {
        match (a_shape, b_shape) {
            (Shape::Sphere(ra), Shape::Sphere(rb)) => {
                let d = sub(a.origin(), b.origin());
                let len = length(d);
                if len <= ra + rb + 0.02 {
                    let n = unit(d);
                    let mut contact = self.contact(
                        a,
                        b,
                        feature_offset,
                        sub(a.origin(), scale(n, *ra)),
                        n,
                        ra + rb - len,
                    );
                    if contact.friction.is_none() {
                        contact.friction =
                            Some(friction::Friction::spheres(a, b, self.clock.time_seconds));
                    }
                    scan.out.push(contact);
                }
            }
            (Shape::Sphere(r), Shape::TriangleMesh(m) | Shape::Convex(m)) => {
                self.mesh_contacts(scan, (a, *r), (b, b_shape, m), false, feature_offset)
            }
            (Shape::TriangleMesh(m) | Shape::Convex(m), Shape::Sphere(r)) => {
                self.mesh_contacts(scan, (b, *r), (a, a_shape, m), true, feature_offset)
            }
            (Shape::Convex(hull), Shape::TriangleMesh(mesh)) => {
                self.convex_mesh_contacts(scan, (a, hull), (b, mesh), feature_offset);
            }
            (Shape::TriangleMesh(mesh), Shape::Convex(hull)) => {
                self.convex_mesh_contacts(scan, (b, hull), (a, mesh), feature_offset);
            }
            (Shape::Convex(ma), Shape::Convex(mb)) => {
                let pair = polyhedron::LedgePair::from_leaves([a.id, b.id], [a_shape, b_shape]);
                let admitted = scan.scheduled.map(|key| (key.a, key.b));
                self.convex_pair_contacts(scan, (a, ma), (b, mb), pair, feature_offset, admitted);
            }
            _ => (),
        }
    }
}

#[inline]
fn exact_sweep_stamp(
    clock: ccd::SweepClock,
    sphere: &Body,
    body: &Body,
) -> (u64, u64, u64, u64, u64) {
    (
        sphere.query_revision,
        sphere.clock_revision,
        body.query_revision,
        clock.last_psi_seconds.to_bits(),
        clock.next_psi_nominal.to_bits(),
    )
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn eval_exact_sphere_triangle(
    clock: ccd::SweepClock,
    sphere: &Body,
    body: &Body,
    surface: &ccd::StaticSurface<'_>,
    local_motion: &dyn Fn() -> (V, V),
    trace_collision: bool,
    triangle: &collision::Triangle,
    tracked: &mut Option<ccd::TrackedAccess<'_>>,
    time: f64,
    best: &mut Option<ScheduledEvent>,
) {
    let face = match tracked.as_mut() {
        Some(tracked_access) => {
            let feature = match &*tracked_access {
                ccd::TrackedAccess::Read(t) => t.feature,
                ccd::TrackedAccess::Mut(t) => t.feature,
            };
            match feature {
                proximity::Feature::Vertex(_) => {
                    if let Some(t) = ccd::vertex_transition(
                        clock,
                        surface,
                        triangle,
                        tracked_access,
                        time,
                        true,
                    ) {
                        let tracked_ref: &proximity::Tracked = match &*tracked_access {
                            ccd::TrackedAccess::Read(t) => t,
                            ccd::TrackedAccess::Mut(t) => t,
                        };
                        ScheduledEvent::consider(
                            best,
                            ScheduledEvent {
                                poly_query: None,
                                elapsed: t,
                                queued: ((clock.time_seconds + t) - clock.last_psi_seconds) as f32,
                                updated: tracked_ref.event_base,
                                priority: tracked_ref.queue_priority(),
                                key: ContactKey {
                                    a: sphere.id.min(body.id),
                                    b: sphere.id.max(body.id),
                                    feature: u64::from(triangle.feature),
                                    region: ContactRegion::Face,
                                },
                                collision: false,
                            },
                        );
                    }
                    None
                }
                proximity::Feature::Edge(_) => {
                    if let Some(t) =
                        ccd::face_transition(clock, surface, triangle, tracked_access, time, true)
                    {
                        let tracked_ref: &proximity::Tracked = match &*tracked_access {
                            ccd::TrackedAccess::Read(t) => t,
                            ccd::TrackedAccess::Mut(t) => t,
                        };
                        ScheduledEvent::consider(
                            best,
                            ScheduledEvent {
                                poly_query: None,
                                elapsed: t,
                                queued: ((clock.time_seconds + t) - clock.last_psi_seconds) as f32,
                                updated: tracked_ref.event_base,
                                priority: tracked_ref.queue_priority(),
                                key: ContactKey {
                                    a: sphere.id.min(body.id),
                                    b: sphere.id.max(body.id),
                                    feature: u64::from(triangle.feature),
                                    region: ContactRegion::Face,
                                },
                                collision: false,
                            },
                        );
                    }
                    None
                }
                proximity::Feature::Face(_) => {
                    ccd::face_event(clock, surface, triangle, Some(tracked_access), time, true)
                }
            }
        }
        None => ccd::face_event(clock, surface, triangle, None, time, true),
    };
    // A retained face schedules its plane hit. A hypothetical hit
    // on one of its edges belongs to a different query and may round
    // to an earlier f32 key even when the geometry is coplanar.
    let retained_face = tracked.as_ref().is_some_and(|q| {
        let feature = match q {
            ccd::TrackedAccess::Read(t) => t.feature,
            ccd::TrackedAccess::Mut(t) => t.feature,
        };
        matches!(feature, proximity::Feature::Face(_))
    });
    let edge = if retained_face {
        None
    } else {
        ccd::feature_event(clock, surface, triangle, tracked.as_mut(), time, true)
    };
    let tracked_ref = tracked.as_ref().map(|t| match t {
        ccd::TrackedAccess::Read(r) => *r,
        ccd::TrackedAccess::Mut(r) => &**r,
    });
    let candidate = match (face, edge) {
        (Some(a), Some(b)) => Some(if a.total_cmp(&b).is_le() { a } else { b }),
        (a, b) => a.or(b),
    }
    .and_then(|t| ccd::queued_collision(clock, surface, triangle, tracked_ref, None, t, time));
    if let Some(t) = candidate {
        if trace_collision {
            eprintln!(
                "CANDIDATE now={} sphere={} mesh={} tri={} t={t:.17} queued={} tracked={:?} vertices={:?}",
                clock.time_seconds,
                sphere.id,
                body.id,
                triangle.feature,
                ((clock.time_seconds + t) - clock.last_psi_seconds) as f32,
                tracked_ref,
                triangle.vertices
            );
        }
        let (p, v) = local_motion();
        let region = triangle.closest_feature(add(p, scale(v, t))).1.into();
        ScheduledEvent::consider(
            best,
            ScheduledEvent {
                poly_query: None,
                collision: true,
                elapsed: t,
                queued: ((clock.time_seconds + t) - clock.last_psi_seconds) as f32,
                updated: tracked_ref.map_or(clock.last_psi_seconds, |p| p.event_base),
                priority: tracked_ref.map_or(0, proximity::Tracked::queue_priority),
                key: ContactKey {
                    a: sphere.id.min(body.id),
                    b: sphere.id.max(body.id),
                    feature: u64::from(triangle.feature),
                    region,
                },
            },
        );
    }
}

fn exact_sphere_mesh_sweep_readonly(
    clock: ccd::SweepClock,
    sphere: &Body,
    body: &Body,
    queries: &proximity::Queries,
    time: f64,
    best: &mut Option<ScheduledEvent>,
) {
    let origin = body.origin();
    let velocity = if sphere.sleeping {
        [0.0; 3]
    } else {
        sphere.velocity.map(f64::from)
    };
    let local_motion_cell = std::cell::OnceCell::new();
    let local_motion = || {
        *local_motion_cell.get_or_init(|| {
            let matrix = body.orientation_basis();
            (
                inverse(matrix, sub(sphere.origin(), origin)),
                inverse(matrix, velocity),
            )
        })
    };
    let surface = ccd::StaticSurface::new(body, sphere, origin);
    let trace_collision = trace::settings()
        .collision
        .is_some_and(|start| clock.time_seconds >= start && clock.time_seconds < start + 0.02);
    let exact = &queries.exact;
    let tracked_map = &queries.tracked;
    for &idx in &queries.sweep_cache.active_indices {
        let &(_, _, ref triangle) = &exact[idx];
        let mut tracked = tracked_map
            .get(&triangle.feature)
            .map(ccd::TrackedAccess::Read);
        eval_exact_sphere_triangle(
            clock,
            sphere,
            body,
            &surface,
            &local_motion,
            trace_collision,
            triangle,
            &mut tracked,
            time,
            best,
        );
    }
}

fn exact_sphere_mesh_sweep(
    clock: ccd::SweepClock,
    sphere: &Body,
    body: &Body,
    queries: &mut proximity::Queries,
    time: f64,
    best: &mut Option<ScheduledEvent>,
) {
    if queries.exact.is_empty() {
        return;
    }
    let stamp = exact_sweep_stamp(clock, sphere, body);
    let rebuild_cache = !queries.sweep_cache.valid || queries.sweep_cache.stamp != stamp;
    if !rebuild_cache && queries.sweep_cache.active_indices.is_empty() {
        return;
    }
    let origin = body.origin();
    let velocity = if sphere.sleeping {
        [0.0; 3]
    } else {
        sphere.velocity.map(f64::from)
    };
    let local_motion_cell = std::cell::OnceCell::new();
    let local_motion = || {
        *local_motion_cell.get_or_init(|| {
            let matrix = body.orientation_basis();
            (
                inverse(matrix, sub(sphere.origin(), origin)),
                inverse(matrix, velocity),
            )
        })
    };
    let surface = ccd::StaticSurface::new(body, sphere, origin);
    let trace_collision = trace::settings()
        .collision
        .is_some_and(|start| clock.time_seconds >= start && clock.time_seconds < start + 0.02);
    let exact = &queries.exact;
    let tracked_map = &mut queries.tracked;
    let sweep_cache = &mut queries.sweep_cache;
    if rebuild_cache {
        sweep_cache.active_indices.clear();
    }
    let iter_len = if rebuild_cache {
        exact.len()
    } else {
        sweep_cache.active_indices.len()
    };
    for pos in 0..iter_len {
        let idx = if rebuild_cache {
            pos
        } else {
            sweep_cache.active_indices[pos]
        };
        let &(_, _, ref triangle) = &exact[idx];
        let mut tracked = tracked_map
            .get_mut(&triangle.feature)
            .map(ccd::TrackedAccess::Mut);
        eval_exact_sphere_triangle(
            clock,
            sphere,
            body,
            &surface,
            &local_motion,
            trace_collision,
            triangle,
            &mut tracked,
            time,
            best,
        );
        if rebuild_cache {
            let tracked_ref = tracked.as_ref().map(|t| match t {
                ccd::TrackedAccess::Read(r) => *r,
                ccd::TrackedAccess::Mut(r) => &**r,
            });
            let keep = match tracked_ref {
                None => true,
                Some(tr) => {
                    // `static_root` is only used by Vertex and Face features, never by Edge.
                    let has_static = !matches!(tr.feature, proximity::Feature::Edge(_))
                        && match tr.static_root {
                            None => true,
                            Some(None) => false,
                            Some(Some(t)) => {
                                t >= clock.time_seconds
                                    || clock.queued_time(t) >= clock.time_seconds
                            }
                        };
                    let has_face_sector = matches!(tr.feature, proximity::Feature::Edge(_))
                        && !matches!(tr.face_sector, Some(None));
                    let has_roots = match tr.collision_roots {
                        None => true,
                        Some(roots) => !roots.is_empty(),
                    };
                    has_static || has_face_sector || has_roots
                }
            };
            if keep {
                sweep_cache.active_indices.push(idx);
            }
        }
    }
    if rebuild_cache {
        sweep_cache.stamp = stamp;
        sweep_cache.valid = true;
    }
}

#[allow(clippy::too_many_arguments)]
fn mesh_sweep(
    sphere: &Body,
    sphere_shape: &Shape,
    velocity: V,
    radius: f64,
    body: &Body,
    body_shape: &Shape,
    mesh: &CollisionMesh,
    time: f64,
    best: &mut Option<ScheduledEvent>,
    world: &PhysicsWorld,
    caches: &mut QueryCaches,
    moving_sweep: &mut MovingSweepCache,
) {
    if !caches.invalid_convex.is_empty()
        && matches!(body.shape, Shape::Convex(_))
        && matches!(sphere.shape, Shape::Sphere(_))
        && caches
            .invalid_convex
            .contains_key(&polyhedron::LedgePair::sphere_convex(sphere, body))
    {
        return;
    }
    let origin = body.origin();
    let local_motion = std::cell::OnceCell::new();
    let local_motion = || {
        *local_motion.get_or_init(|| {
            let matrix = body.orientation_basis();
            (
                inverse(matrix, sub(sphere.origin(), origin)),
                inverse(matrix, velocity),
            )
        })
    };
    let fixed_surface = body.fixed
        && sphere.center_offset == [0.; 3]
        && matches!(body_shape, Shape::TriangleMesh(_));
    let exact_only = fixed_surface
        && matches!(world.bodies[&sphere.id].shape, Shape::Sphere(_))
        && matches!(world.bodies[&body.id].shape, Shape::TriangleMesh(_));
    with_triangle_scratch(|triangles| {
        if !exact_only {
            let (p, v) = local_motion();
            let bounds = Aabb::point(p)
                .union(Aabb::point(add(p, scale(v, time))))
                .expanded(radius + 0.02);
            mesh.query(bounds, triangles);
            if fixed_surface {
                for triangle in world.exact_sphere_triangles(sphere.id, body.id) {
                    if !triangles
                        .iter()
                        .any(|candidate| candidate.feature == triangle.feature)
                    {
                        triangles.push(triangle);
                    }
                }
            }
        }
        let is_compound = matches!(world.bodies[&body.id].shape, Shape::Compound(_));
        // The compound has one terminal query per convex child. Its other
        // triangles must not queue independent roots on a shared edge.
        // The retained feature also owns the initial hit of a sleeping core.
        let compound_feature = if is_compound
            && matches!(body_shape, Shape::Convex(_))
            && let Some(query) = caches.sphere_compounds.get(&(sphere.id, body.id))
        {
            let Some((handle, base)) = query.exact_feature(mesh) else {
                return;
            };
            if handle.kind == 0 {
                if let Some(event) = query.point_event(world, sphere, body, mesh, time) {
                    ScheduledEvent::consider(best, event);
                }
                return;
            }
            Some((handle, base))
        } else {
            None
        };
        let exact_hull = !exact_only && world.sphere_hull_is_exact(sphere.id, body.id);
        // A static or sleeping convex core still has a single terminal mindist.
        // Individual triangles from the static sweep cannot schedule a
        // collision before the terminal query becomes exact.
        if (body.sleeping || body.fixed)
            && !exact_hull
            && matches!(world.bodies[&sphere.id].shape, Shape::Sphere(_))
            && matches!(world.bodies[&body.id].shape, Shape::Convex(_))
        {
            return;
        }
        let hull_feature = if matches!(world.bodies[&body.id].shape, Shape::Convex(_))
            && (!triangles.is_empty() || exact_hull)
        {
            world.tracked_sphere_hull(sphere.id, body.id)
        } else {
            None
        };
        // next_event_B_POLY dispatches from the retained synapse. A vertex on
        // one terminal hull can move into an incident edge on another face of
        // that same hull before it collides (0x1002d4d0 → 0x1002c260). Fixed
        // and sleeping bodies still use the convex query and its event base.
        if exact_hull
            && let Some(vertex) = hull_feature.filter(|(handle, _)| handle.kind == 0)
        {
            if let Some(event) =
                polyhedron::sphere_point_event(world, sphere, body, mesh, vertex, time)
            {
                ScheduledEvent::consider(best, event);
            }
            return;
        }
        // Any terminal convex hull (awake, sleeping, or fixed) retains a single
        // directed edge or face on its compact ledge. During the approach the
        // sphere can cross an incident face's sector plane before the projected
        // edge hit; the sector event must refresh that same ledge
        // (0x1002d450, 0x100181c4).
        let terminal_feature = hull_feature.filter(|(handle, _)| exact_hull && handle.kind != 0);
        // The native event retains a single ledge mindist. Do not schedule
        // an independent edge hit through a seam while a face is tracked.
        // At delivery simulate_time_event (0x100181c4) can walk to the
        // other incident face before creating the contact from that mindist.
        let ledge_query = compound_feature.or(terminal_feature).map(|(handle, _)| {
            (
                polyhedron::LedgePair::from_leaves(
                    [sphere.id, body.id],
                    [sphere_shape, body_shape],
                ),
                (handle.edge / 3) as u32,
            )
        });
        let feature = hull_feature.or(compound_feature);
        let hull_face = feature.filter(|(handle, _)| handle.kind == 2);
        let hull_edge = feature.filter(|(handle, _)| handle.kind == 1);
        let moving_hull = terminal_feature.is_some() || compound_feature.is_some();
        // The exact ledge query follows the moving feature until it is rechecked.
        // A bound in the mesh's current pose can miss it rotating into range.
        if moving_hull
            && let Some(face) = hull_face
                .map(|(handle, _)| handle.edge / 3)
                .or_else(|| hull_edge.map(|(handle, _)| handle.edge / 3))
            && !triangles
                .iter()
                .any(|triangle| triangle.feature as usize == face)
            && let Some(triangle) = mesh
                .triangles()
                .iter()
                .find(|triangle| triangle.feature as usize == face)
        {
            triangles.push(*triangle);
        }
        let (hull_edge_hit, transition) = hull_edge
            .filter(|_| moving_hull)
            .map(|(handle, base)| {
                ccd::moving_hull_edge_events(
                    world,
                    sphere,
                    body,
                    mesh.topology().edge_faces(handle.edge),
                    base,
                    time,
                )
            })
            .unwrap_or_default();
        if let (Some((handle, base)), Some(elapsed)) = (hull_edge, transition) {
            ScheduledEvent::consider(
                best,
                ScheduledEvent {
                    poly_query: ledge_query,
                    collision: false,
                    elapsed,
                    queued: ((world.clock.time_seconds + elapsed) - world.clock.last_psi_seconds)
                        as f32,
                    updated: base,
                    priority: 0,
                    key: ContactKey {
                        a: sphere.id.min(body.id),
                        b: sphere.id.max(body.id),
                        feature: (handle.edge / 3) as u64,
                        region: ContactRegion::Face,
                    },
                },
            );
        }
        if !triangles.is_empty()
            && matches!(body_shape, Shape::Convex(_))
            && world
                .bodies
                .get(&body.id)
                .is_some_and(|body| matches!(body.shape, Shape::Compound(_)))
        {
            // Keep the face's directed entry across changes in separation.
            // Each convex child is a distinct compact ledge.
            polyhedron::sphere_convex(world.query_context(), caches, sphere, body, mesh, true);
        }
        let clock = ccd::SweepClock::from_world(world);
        let surface = ccd::StaticSurface::new(body, sphere, origin);
        // PSI refresh dispatches exact synapses (0x1001777f), including BK
        // sector events outside the swept bounds. For a terminal static mesh
        // the other triangles are filtered out anyway. Each exact synapse
        // has its own priority, independent of how it was reached here.
        let query_tracked = world
            .sphere_queries
            .get(&(sphere.id, body.id))
            .map(|q| &q.tracked);
        let exact = exact_only.then(|| world.scheduled_sphere_triangles(sphere.id, body.id));
        let triangles_iter = triangles.iter().copied().chain(exact.into_iter().flatten());
        for triangle in triangles_iter {
            if ledge_query.is_some_and(|(_, feature)| feature != triangle.feature) {
                continue;
            }
            let tracked_face =
                hull_face.filter(|(handle, _)| handle.edge / 3 == triangle.feature as usize);
            let face_base = tracked_face.map(|(_, time)| time);
            let tracked_edge = hull_edge
                .filter(|(handle, _)| moving_hull && handle.edge / 3 == triangle.feature as usize);
            let exact_triangle =
                exact_only || world.sphere_query_is_exact(sphere.id, body.id, triangle.feature);
            if !exact_triangle && !(moving_hull && face_base.is_some()) && tracked_edge.is_none() {
                continue;
            }
            let tracked = query_tracked.and_then(|map| map.get(&triangle.feature));
            let mut tracked_access = tracked.map(ccd::TrackedAccess::Read);
            if body.fixed
                && ledge_query.is_none()
                && sphere.center_offset == [0.; 3]
                && let Some(tracked_acc) = tracked_access.as_mut()
                && let Some(t) =
                    ccd::vertex_transition(clock, &surface, &triangle, tracked_acc, time, false)
                        .or_else(|| {
                            ccd::face_transition(
                                clock,
                                &surface,
                                &triangle,
                                tracked_acc,
                                time,
                                false,
                            )
                        })
            {
                let tracked = tracked.unwrap();
                ScheduledEvent::consider(
                    best,
                    ScheduledEvent {
                        poly_query: None,
                        elapsed: t,
                        queued: ((world.clock.time_seconds + t) - world.clock.last_psi_seconds)
                            as f32,
                        updated: tracked.event_base,
                        priority: tracked.queue_priority(),
                        key: ContactKey {
                            a: sphere.id.min(body.id),
                            b: sphere.id.max(body.id),
                            feature: u64::from(triangle.feature),
                            region: ContactRegion::Face,
                        },
                        collision: false,
                    },
                );
            }
            let precise = (body.fixed || body.sleeping)
                && ledge_query.is_none()
                && sphere.center_offset == [0.; 3];
            let inside_margin = !precise && {
                let (p, _) = local_motion();
                length(sub(p, triangle.closest(p))) <= radius
            };
            if inside_margin && face_base.is_none() && tracked_edge.is_none() {
                continue;
            }
            let face = if ledge_query.is_some() && tracked_edge.is_some() {
                None
            } else if precise {
                ccd::face_event(
                    clock,
                    &surface,
                    &triangle,
                    tracked_access.as_mut(),
                    time,
                    false,
                )
            } else {
                // calc_next_event_BF uses the retained edge's start point as
                // the face origin (0x1002b408), including on a single hull.
                let extra = tracked_face.map_or(0, |(handle, _)| ((handle.edge % 3) as u64 + 1) << 2)
                    | u64::from(face_base.is_some())
                    | (u64::from(exact_hull) << 1);
                let triangle = tracked_face.map_or(triangle, |(handle, _)| collision::Triangle {
                    vertices: std::array::from_fn(|i| triangle.vertices[(handle.edge + i) % 3]),
                    feature: triangle.feature,
                });
                ccd::moving_face_event_cached(
                    world,
                    sphere,
                    body,
                    ccd::MovingFaceQuery {
                        mesh_ptr: mesh as *const CollisionMesh as usize,
                        triangle: &triangle,
                        face_base,
                        exact_hull,
                        extra,
                        limit: time,
                    },
                    moving_sweep,
                )
            };
            let edge = if tracked_edge.is_some() {
                hull_edge_hit
            } else if ledge_query.is_some() || !exact_triangle {
                None
            } else if precise {
                ccd::feature_event(
                    clock,
                    &surface,
                    &triangle,
                    tracked_access.as_mut(),
                    time,
                    false,
                )
            } else if inside_margin {
                None
            } else {
                ccd::moving_feature_event_cached(
                    world,
                    sphere,
                    body,
                    mesh as *const CollisionMesh as usize,
                    &triangle,
                    time,
                    moving_sweep,
                )
            };
            let candidate = face.into_iter().chain(edge).min_by(f64::total_cmp);
            // Queue rasterization and the short-interval conservative retry are
            // manager semantics for movable partners as well as fixed surfaces.
            let sector_time = tracked_edge.or(tracked_face).and_then(|(_, base)| {
                world.sphere_queries.get(&(sphere.id, body.id))?
                    .convex_sector_time.filter(|&t| t == base)
            });
            let candidate = candidate.and_then(|t| {
                if t < f64::from(1e-6_f32)
                    && terminal_feature.is_some()
                    && world.inserted_sphere_hull(sphere.id, body.id, world.clock.time_seconds)
                {
                    return Some(0.);
                }
                ccd::queued_collision(clock, &surface, &triangle, tracked, sector_time, t, time)
            });
            if let Some(t) = candidate {
                if trace::settings().collision.is_some_and(|start| {
                    world.clock.time_seconds >= start && world.clock.time_seconds < start + 0.02
                }) {
                    eprintln!(
                        "CANDIDATE now={} sphere={} mesh={} tri={} t={t:.17} queued={} tracked={:?} vertices={:?}",
                        world.clock.time_seconds,
                        sphere.id,
                        body.id,
                        triangle.feature,
                        ((world.clock.time_seconds + t) - world.clock.last_psi_seconds) as f32,
                        tracked,
                        triangle.vertices
                    );
                }
                let (p, v) = local_motion();
                let region = triangle.closest_feature(add(p, scale(v, t))).1.into();
                ScheduledEvent::consider(
                    best,
                    ScheduledEvent {
                        poly_query: ledge_query,
                        collision: true,
                        elapsed: t,
                        queued: ((world.clock.time_seconds + t) - world.clock.last_psi_seconds)
                            as f32,
                        // A sector event refreshes just this query. Equal-time
                        // events insert before entries still queued by the PSI.
                        updated: compound_feature.map(|(_, time)| time).unwrap_or_else(|| {
                            tracked.map_or(world.clock.last_psi_seconds, |p| p.event_base)
                        }),
                        priority: tracked.map_or(0, proximity::Tracked::queue_priority),
                        key: ContactKey {
                            a: sphere.id.min(body.id),
                            b: sphere.id.max(body.id),
                            feature: u64::from(triangle.feature),
                            region,
                        },
                    },
                );
            }
        }
    });
}
