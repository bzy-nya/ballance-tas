//! Closest finite features for convex ledges against triangle ledges.
use super::motion::CollisionSpeeds;
use super::poly_query::{QueryFailure, TopologyView};
use super::{
    Body, ContactKey, ContactRegion, CowFastMap, FastMap, PhysicsWorld, QueryCaches,
    QueryContext, ScheduledEvent, Shape,
    collision::{CollisionMesh, Triangle},
    math::*,
};
use crate::numerics::{
    Extended, add as wide_add, load, load_single, mul, spill_double, square_root, store_double,
    store_single, sub as wide_sub, sub_double,
};
use std::cell::RefCell;

type PosePair = [(V, M); 2];

const RASTER_INLINE_SLOTS: usize = 24;

struct RasterPoses<'a> {
    bodies: [&'a Body; 2],
    fixed_poses: [Option<(V, M)>; 2],
    mask: std::cell::Cell<u32>,
    inline: RefCell<[std::mem::MaybeUninit<PosePair>; RASTER_INLINE_SLOTS]>,
    overflow: RefCell<Vec<(usize, PosePair)>>,
}

impl<'a> RasterPoses<'a> {
    fn new(bodies: [&'a Body; 2]) -> Self {
        let fixed_poses = bodies.map(|body| {
            body.fixed
                .then(|| (body.origin(), body.orientation_basis()))
        });
        Self {
            bodies,
            fixed_poses,
            mask: std::cell::Cell::new(0),
            inline: RefCell::new([std::mem::MaybeUninit::uninit(); RASTER_INLINE_SLOTS]),
            overflow: RefCell::new(Vec::new()),
        }
    }

    #[inline]
    fn evaluate(&self, time: f64) -> PosePair {
        [
            self.fixed_poses[0].unwrap_or_else(|| self.bodies[0].pose_at(time)),
            self.fixed_poses[1].unwrap_or_else(|| self.bodies[1].pose_at(time)),
        ]
    }

    fn at(&self, time: f64, index: Option<usize>) -> PosePair {
        let Some(index) = index else {
            return self.evaluate(time);
        };
        // The original solvers share caches across feature transitions.
        // A raster index keeps its first pose pair, while the secant samples
        // bypass the raster cache (0x10037a00 and 0x1003783e–0x1003784c).
        if index < RASTER_INLINE_SLOTS {
            let bit = 1u32 << index;
            let mask = self.mask.get();
            if mask & bit != 0 {
                let inline = self.inline.borrow();
                // SAFETY: bit `index` in `mask` is only set immediately after
                // initializing `inline[index]` with a `Copy` `PosePair`.
                return unsafe { inline[index].assume_init() };
            }
            let poses = self.evaluate(time);
            self.inline.borrow_mut()[index].write(poses);
            self.mask.set(mask | bit);
            return poses;
        }
        let mut overflow = self.overflow.borrow_mut();
        if let Some((_, poses)) = overflow.iter().find(|(entry, _)| *entry == index) {
            return *poses;
        }
        let poses = self.evaluate(time);
        overflow.push((index, poses));
        poses
    }
}

#[derive(Clone)]
pub(super) struct Queue {
    stamp: Option<PairStamp>,
    revival: Option<f64>,
    lifecycle: LedgeLifecycle,
    terminal_exact_order: Option<u64>,
    invalid_terminal: bool,
    failed_timed_recheck: bool,
    events: Vec<(f64, ScheduledEvent)>,
    rechecks: Vec<(u64, bool)>,
}
#[derive(Clone)]
enum LedgeLifecycle {
    Surface(super::mindist::Lifecycle),
    Terminal(super::mindist::Lifecycle<()>),
}
impl Queue {
    fn new(lifecycle: LedgeLifecycle) -> Self {
        Self {
            stamp: None,
            revival: None,
            lifecycle,
            terminal_exact_order: None,
            invalid_terminal: false,
            failed_timed_recheck: false,
            events: Vec::new(),
            rechecks: Vec::new(),
        }
    }

    fn restore_from(&mut self, src: &Self) {
        if self.stamp != src.stamp {
            self.stamp.clone_from(&src.stamp);
        }
        self.revival = src.revival;
        match (&mut self.lifecycle, &src.lifecycle) {
            (LedgeLifecycle::Surface(dst), LedgeLifecycle::Surface(s)) => dst.restore_from(s),
            (LedgeLifecycle::Terminal(dst), LedgeLifecycle::Terminal(s)) => dst.restore_from(s),
            _ => self.lifecycle.clone_from(&src.lifecycle),
        }
        self.terminal_exact_order = src.terminal_exact_order;
        self.invalid_terminal = src.invalid_terminal;
        self.failed_timed_recheck = src.failed_timed_recheck;
        if !self.events.is_empty() || !src.events.is_empty() {
            self.events.clone_from(&src.events);
        }
        if !self.rechecks.is_empty() || !src.rechecks.is_empty() {
            self.rechecks.clone_from(&src.rechecks);
        }
    }

    #[inline]
    fn set_recheck(&mut self, feature: u64, short_delay: bool) {
        match self.rechecks.binary_search_by_key(&feature, |&(k, _)| k) {
            Ok(i) => self.rechecks[i].1 = short_delay,
            Err(i) => self.rechecks.insert(i, (feature, short_delay)),
        }
    }

    #[inline]
    fn recheck_value(&self, feature: u64) -> Option<bool> {
        self.rechecks
            .binary_search_by_key(&feature, |&(k, _)| k)
            .ok()
            .map(|i| self.rechecks[i].1)
    }
}

/// Secondary-indexed `LedgePair -> Queue` map enabling O(degree) cleanup when
/// a broadphase overlap ends instead of scanning all cached pairs world-wide.
#[derive(Clone, Default)]
pub(super) struct PolyQueueMap {
    entries: CowFastMap<LedgePair, Queue>,
    by_bodies: std::sync::Arc<FastMap<(u32, u32), Vec<LedgePair>>>,
}

impl PolyQueueMap {
    pub(super) fn listeners_before(
        &self, body: &Body,
        mesh: &Body,
        clock: &super::mindist::HullClock,
        key: f32,
        limit: usize,
    ) -> usize {
        let pair = LedgePair::from_leaves([body.id, mesh.id], [&body.shape, &mesh.shape]);
        match self.get(&pair).map(|q| &q.lifecycle) {
            Some(LedgeLifecycle::Surface(life)) => life.listeners_before(clock, key, limit),
            _ => 0,
        }
    }

    pub(super) fn cache_invalid_surface_poses(&self, world: &PhysicsWorld) {
        for (pair, queue) in self.entries.iter() {
            if let LedgeLifecycle::Surface(ref lifecycle) = queue.lifecycle
                && lifecycle.has_invalid()
                && let Some(body) = world.bodies.get(&pair.bodies[0])
                && !body.sleeping
            {
                body.object_pose(world.clock.time_seconds);
            }
        }
    }

    #[inline]
    pub(super) fn get(&self, pair: &LedgePair) -> Option<&Queue> {
        self.entries.get(pair)
    }

    #[inline]
    pub(super) fn get_mut(&mut self, pair: &LedgePair) -> Option<&mut Queue> {
        self.entries.get_mut(pair)
    }

    #[inline]
    pub(super) fn contains_key(&self, pair: &LedgePair) -> bool {
        self.entries.contains_key(pair)
    }

    #[inline]
    pub(super) fn get_or_insert_with(
        &mut self,
        pair: LedgePair,
        make: impl FnOnce() -> Queue,
    ) -> &mut Queue {
        self.entries.get_or_insert_with(pair, || {
            std::sync::Arc::make_mut(&mut self.by_bodies)
                .entry((pair.bodies[0], pair.bodies[1]))
                .or_default()
                .push(pair);
            make()
        })
    }

    #[inline]
    pub(super) fn remove(&mut self, pair: &LedgePair) -> Option<Queue> {
        let removed = self.entries.remove(pair)?;
        let by_bodies = std::sync::Arc::make_mut(&mut self.by_bodies);
        if let Some(list) = by_bodies.get_mut(&(pair.bodies[0], pair.bodies[1])) {
            if let Some(pos) = list.iter().position(|p| p == pair) {
                list.swap_remove(pos);
            }
            if list.is_empty() {
                by_bodies.remove(&(pair.bodies[0], pair.bodies[1]));
            }
        }
        Some(removed)
    }

    #[inline]
    pub(super) fn remove_bodies(&mut self, a: u32, b: u32) {
        if !self.by_bodies.contains_key(&(a, b)) {
            return;
        }
        if let Some(pairs) = std::sync::Arc::make_mut(&mut self.by_bodies).remove(&(a, b)) {
            for pair in pairs {
                self.entries.remove(&pair);
            }
        }
    }

    pub(super) fn retain_body_not(&mut self, id: u32) {
        self.entries.retain(|pair, _| !pair.contains(id));
        if !self.by_bodies.is_empty() && self.by_bodies.keys().any(|&(a, b)| a == id || b == id) {
            std::sync::Arc::make_mut(&mut self.by_bodies).retain(|&(a, b), _| a != id && b != id);
        }
    }

    pub(super) fn rebase_clock(&mut self, old_time: f64) {
        for queue in self.entries.values_mut() {
            queue.stamp = None;
            queue.revival = queue.revival.map(|t| (t - old_time).min(0.));
            queue.events.clear();
            match &mut queue.lifecycle {
                LedgeLifecycle::Surface(lc) => lc.rebase_clock(old_time),
                LedgeLifecycle::Terminal(lc) => lc.rebase_clock(old_time),
            }
        }
    }

    pub(super) fn restore_from(&mut self, src: &Self) {
        self.entries
            .restore_from_with(&src.entries, Queue::restore_from);
        if !std::sync::Arc::ptr_eq(&self.by_bodies, &src.by_bodies) {
            if src.by_bodies.len() <= 32
                && let Some(dst) = std::sync::Arc::get_mut(&mut self.by_bodies)
            {
                dst.clone_from(&src.by_bodies);
            } else {
                self.by_bodies = std::sync::Arc::clone(&src.by_bodies);
            }
        }
    }
}

impl std::ops::Index<&LedgePair> for PolyQueueMap {
    type Output = Queue;

    #[inline]
    fn index(&self, pair: &LedgePair) -> &Self::Output {
        &self.entries[pair]
    }
}

#[derive(Clone, Default)]
enum PolyPairFeatures {
    #[default]
    Empty,
    Single(u32, Tracked),
    Many(FastMap<u32, Tracked>),
}

impl PolyPairFeatures {
    #[inline]
    fn is_empty(&self) -> bool {
        match self {
            Self::Empty => true,
            Self::Single(_, _) => false,
            Self::Many(map) => map.is_empty(),
        }
    }

    #[inline]
    fn get(&self, feat: &u32) -> Option<&Tracked> {
        match self {
            Self::Empty => None,
            Self::Single(k, v) => (k == feat).then_some(v),
            Self::Many(map) => map.get(feat),
        }
    }

    #[inline]
    fn insert(&mut self, feat: u32, value: Tracked) -> Option<Tracked> {
        match self {
            Self::Empty => {
                *self = Self::Single(feat, value);
                None
            }
            Self::Single(k, v) => {
                if *k == feat {
                    Some(std::mem::replace(v, value))
                } else {
                    let (ok, ov) = (*k, *v);
                    let mut map = FastMap::default();
                    map.reserve(4);
                    map.insert(ok, ov);
                    map.insert(feat, value);
                    *self = Self::Many(map);
                    None
                }
            }
            Self::Many(map) => map.insert(feat, value),
        }
    }

    #[inline]
    fn remove(&mut self, feat: &u32) -> Option<Tracked> {
        match self {
            Self::Empty => None,
            Self::Single(k, _) if k == feat => {
                let Self::Single(_, v) = std::mem::take(self) else {
                    unreachable!()
                };
                Some(v)
            }
            Self::Single(_, _) => None,
            Self::Many(map) => map.remove(feat),
        }
    }

    fn restore_from(&mut self, src: &Self) {
        match (self, src) {
            (Self::Many(dst), Self::Many(s)) => dst.clone_from(s),
            (dst, s) => dst.clone_from(s),
        }
    }
}

/// Two-level per-`LedgePair` tracked feature map with secondary `(body_a, body_b)`
/// index for O(degree) cleanup and fine-grained CoW sharing across checkpoints.
#[derive(Clone, Default)]
pub(super) struct PolyFeatureMap {
    entries: CowFastMap<LedgePair, PolyPairFeatures>,
    by_bodies: std::sync::Arc<FastMap<(u32, u32), Vec<LedgePair>>>,
}

impl PolyFeatureMap {
    #[inline]
    pub(super) fn get(&self, key: &(LedgePair, u32)) -> Option<&Tracked> {
        self.entries.get(&key.0)?.get(&key.1)
    }

    #[inline]
    pub(super) fn insert(&mut self, key: (LedgePair, u32), value: Tracked) -> Option<Tracked> {
        let (pair, feature) = key;
        self.entries
            .get_or_insert_with(pair, || {
                std::sync::Arc::make_mut(&mut self.by_bodies)
                    .entry((pair.bodies[0], pair.bodies[1]))
                    .or_default()
                    .push(pair);
                PolyPairFeatures::default()
            })
            .insert(feature, value)
    }

    #[inline]
    pub(super) fn remove(&mut self, key: &(LedgePair, u32)) -> Option<Tracked> {
        if self.get(key).is_none() {
            return None;
        }
        let pair_map = self.entries.get_mut(&key.0)?;
        let removed = pair_map.remove(&key.1)?;
        if pair_map.is_empty() {
            self.entries.remove(&key.0);
            let by_bodies = std::sync::Arc::make_mut(&mut self.by_bodies);
            if let Some(list) = by_bodies.get_mut(&(key.0.bodies[0], key.0.bodies[1])) {
                if let Some(pos) = list.iter().position(|p| p == &key.0) {
                    list.swap_remove(pos);
                }
                if list.is_empty() {
                    by_bodies.remove(&(key.0.bodies[0], key.0.bodies[1]));
                }
            }
        }
        Some(removed)
    }

    #[inline]
    pub(super) fn remove_bodies(&mut self, a: u32, b: u32) {
        if !self.by_bodies.contains_key(&(a, b)) {
            return;
        }
        if let Some(pairs) = std::sync::Arc::make_mut(&mut self.by_bodies).remove(&(a, b)) {
            for pair in pairs {
                self.entries.remove(&pair);
            }
        }
    }

    pub(super) fn retain_body_not(&mut self, id: u32) {
        self.entries.retain(|pair, _| !pair.contains(id));
        if !self.by_bodies.is_empty() && self.by_bodies.keys().any(|&(a, b)| a == id || b == id) {
            std::sync::Arc::make_mut(&mut self.by_bodies).retain(|&(a, b), _| a != id && b != id);
        }
    }

    pub(super) fn restore_from(&mut self, src: &Self) {
        self.entries
            .restore_from_with(&src.entries, PolyPairFeatures::restore_from);
        if !std::sync::Arc::ptr_eq(&self.by_bodies, &src.by_bodies) {
            if src.by_bodies.len() <= 32
                && let Some(dst) = std::sync::Arc::get_mut(&mut self.by_bodies)
            {
                dst.clone_from(&src.by_bodies);
            } else {
                self.by_bodies = std::sync::Arc::clone(&src.by_bodies);
            }
        }
    }
}

impl std::ops::Index<&(LedgePair, u32)> for PolyFeatureMap {
    type Output = Tracked;

    #[inline]
    fn index(&self, key: &(LedgePair, u32)) -> &Self::Output {
        self.get(key).expect("missing PolyFeatureMap entry")
    }
}
#[derive(Clone, Copy)]
pub(super) struct Tracked {
    pub handles: [super::poly_query::Handle; 2],
    pub serial: u64,
}
/// Feature handles and admission queues belong to a pair of immutable ledges,
/// not merely two scene objects. Compound objects contain multiple ledges.
/// These addresses are instance-local cache identities, never event priorities.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct LedgePair {
    bodies: [u32; 2],
    ledges: [usize; 2],
}
impl LedgePair {
    #[cfg(test)]
    pub(super) fn new(a: &Body, b: &Body) -> Self {
        Self::from_leaves([a.id, b.id], [&a.shape, &b.shape])
    }
    pub(super) fn sphere_convex(sphere: &Body, hull: &Body) -> Self {
        let pair = if sphere.id < hull.id {
            [sphere, hull]
        } else {
            [hull, sphere]
        };
        Self::from_leaves(pair.map(|body| body.id), pair.map(|body| &body.shape))
    }

    pub(super) fn from_leaves(bodies: [u32; 2], leaves: [&Shape; 2]) -> Self {
        let address = |leaf: &Shape| match leaf {
            Shape::Convex(mesh) | Shape::TriangleMesh(mesh) => {
                std::sync::Arc::as_ptr(mesh) as usize
            }
            Shape::Sphere(_) => 0,
            Shape::Compound(_) => unreachable!("polyhedron query requires individual mesh leaves"),
        };
        Self {
            bodies,
            ledges: leaves.map(address),
        }
    }
    pub(super) fn from_meshes(bodies: [u32; 2], meshes: [Option<&CollisionMesh>; 2]) -> Self {
        Self {
            bodies,
            ledges: meshes.map(|mesh| mesh.map_or(0, |m| m as *const CollisionMesh as usize)),
        }
    }
    pub fn contains(self, id: u32) -> bool {
        self.bodies.contains(&id)
    }
    pub(super) fn ledges_for(a: u32, b: u32) -> std::ops::RangeInclusive<Self> {
        let bodies = [a, b];
        Self {
            bodies,
            ledges: [0; 2],
        }..=Self {
            bodies,
            ledges: [usize::MAX; 2],
        }
    }
    pub(super) fn leaf_range_a(bodies: [u32; 2], leaf_a: &Shape) -> std::ops::RangeInclusive<Self> {
        let addr = match leaf_a {
            Shape::Convex(mesh) | Shape::TriangleMesh(mesh) => {
                std::sync::Arc::as_ptr(mesh) as usize
            }
            Shape::Sphere(_) => 0,
            Shape::Compound(_) => unreachable!("polyhedron query requires individual mesh leaves"),
        };
        Self {
            bodies,
            ledges: [addr, 0],
        }..=Self {
            bodies,
            ledges: [addr, usize::MAX],
        }
    }
}
pub(super) fn sphere_convex(
    ctx: QueryContext<'_>,
    caches: &mut QueryCaches,
    sphere: &Body,
    body: &Body,
    hull: &CollisionMesh,
    publish: bool,
) -> Option<super::poly_query::Handle> {
    let key = (
        LedgePair::from_meshes([sphere.id, body.id], [None, Some(hull)]),
        0,
    );
    let previous = caches.poly_features.get(&key).copied();
    let (_, handles) = super::poly_query::point_convex(
        sphere,
        body,
        hull,
        previous.map(|entry| entry.handles),
        ctx.time_seconds,
    )?;
    if publish {
        let serial = previous.map_or_else(|| caches.next_serial(), |entry| entry.serial);
        caches
            .poly_features
            .insert(key, Tracked { handles, serial });
    }
    Some(handles[1])
}

#[derive(Clone, Default)]
pub(super) struct SphereCompound {
    stamp: Option<PairStamp>,
    parent: super::mindist::Lifecycle<()>,
    children: Vec<(usize, SphereConvexChild)>,
}

#[derive(Clone, Default)]
struct SphereConvexChild {
    recheck: bool,
    lifecycle: super::mindist::Lifecycle<()>,
    exact_order: Option<u64>,
    last: Option<([super::poly_query::Handle; 2], Feature, f64)>,
}

impl SphereCompound {
    #[inline]
    fn child(&self, key: usize) -> Option<&SphereConvexChild> {
        self.children
            .iter()
            .find_map(|(k, v)| (*k == key).then_some(v))
    }

    #[inline]
    fn child_mut(&mut self, key: usize) -> Option<&mut SphereConvexChild> {
        self.children
            .iter_mut()
            .find_map(|(k, v)| (*k == key).then_some(v))
    }

    #[inline]
    fn ensure_child(&mut self, key: usize) {
        if !self.children.iter().any(|(k, _)| *k == key) {
            self.children.push((key, SphereConvexChild::default()));
        }
    }

    #[inline]
    fn remove_child(&mut self, key: usize) {
        if let Some(pos) = self.children.iter().position(|(k, _)| *k == key) {
            self.children.swap_remove(pos);
        }
    }

    pub(super) fn rebase_clock(&mut self, old_time: f64) {
        self.stamp = None;
        self.parent.rebase_clock(old_time);
        for (_, child) in &mut self.children {
            child.lifecycle.rebase_clock(old_time);
            if let Some((_, _, base)) = &mut child.last {
                *base = (*base - old_time).min(0.);
            }
        }
    }

    pub fn is_current(&self, ctx: QueryContext<'_>, sphere: &Body, body: &Body) -> bool {
        let stamp = stamp(ctx, sphere, body);
        self.stamp.as_ref() == Some(&stamp) && self.children.iter().all(|(_, child)| !child.recheck)
    }

    pub fn update(
        &mut self,
        ctx: QueryContext<'_>,
        poly_serial: &mut u64,
        sphere: &Body,
        body: &Body,
        leaves: &[&Shape],
    ) {
        let stamp = stamp(ctx, sphere, body);
        let motion_changed = self.stamp.as_ref() != Some(&stamp);
        if !motion_changed && self.children.iter().all(|(_, child)| !child.recheck) {
            return;
        }
        self.stamp = Some(stamp);
        let radius = sphere.radius();
        let now = ctx.time_seconds;
        let (first, second) = if ctx.broadphase.pair_owner(sphere.id, body.id) == Some(body.id) {
            (body, sphere)
        } else {
            (sphere, body)
        };
        let scan = motion_changed
            .then(|| self.parent.compound_scan_range(ctx, first, second))
            .flatten();
        let (origin, basis) = body.pose_at(now);
        let center = inverse(basis, sub(sphere.position, origin));
        for shape in leaves {
            let Shape::Convex(mesh) = shape else {
                continue;
            };
            let key = std::sync::Arc::as_ptr(mesh) as usize;
            if let Some(scan) = scan {
                if mesh.compact_bounds_intersect(center, radius + scan) {
                    self.ensure_child(key);
                } else {
                    self.remove_child(key);
                }
            }
            let Some(child) = self.child_mut(key) else {
                continue;
            };
            if !motion_changed && !child.recheck {
                continue;
            }
            // create_exact_mindists hashes the previous pair of ledges in
            // synapse order (0x10016db0), but looks up the new pair in
            // watcher order (0x10016d80). With the compound first those
            // orders disagree because the ball occupies synapse zero.
            // A new walk must not inherit the old directed face edge.
            if scan.is_some() && first.id == body.id {
                *child = SphereConvexChild::default();
            }
            child.recheck = false;
            child
                .lifecycle
                .update_terminal(ctx, sphere, body, true, || {
                    let (mut closest, handles) = super::poly_query::point_convex(
                        sphere,
                        body,
                        mesh,
                        child.last.map(|(handles, _, _)| handles),
                        now,
                    )?;
                    child.last = Some((handles, closest.b, now));
                    closest.distance -= radius;
                    closest.plane = Some(unit(sub(closest.points[0], closest.points[1])));
                    Some(closest)
                });
            if child.lifecycle.is_exact(0) {
                child.exact_order.get_or_insert_with(|| {
                    let s = *poly_serial;
                    *poly_serial += 1;
                    s
                });
            } else {
                child.exact_order = None;
            }
        }
    }

    pub fn edge(&self, mesh: &CollisionMesh) -> Option<[V; 2]> {
        let child = self.child(mesh as *const CollisionMesh as usize)?;
        let (_, Feature::Edge(edge), _) = child.last? else {
            return None;
        };
        Some(edge)
    }

    pub fn point_event(
        &self,
        world: &PhysicsWorld,
        sphere: &Body,
        body: &Body,
        mesh: &CollisionMesh,
        limit: f64,
    ) -> Option<ScheduledEvent> {
        let child = self.child(mesh as *const CollisionMesh as usize)?;
        let ([_, handle], Feature::Point(_), base) = child.last? else {
            return None;
        };
        if !child.lifecycle.is_exact(0) {
            return None;
        }
        sphere_point_event(world, sphere, body, mesh, (handle, base), limit)
    }

    pub fn exact_face(&self, mesh: &CollisionMesh) -> Option<(super::poly_query::Handle, f64)> {
        self.exact_feature(mesh)
            .filter(|(handle, _)| handle.kind == 2)
    }

    pub fn exact_feature(&self, mesh: &CollisionMesh) -> Option<(super::poly_query::Handle, f64)> {
        let child = self.child(mesh as *const CollisionMesh as usize)?;
        let ([_, handle], _, base) = child.last?;
        child.lifecycle.is_exact(0).then_some((handle, base))
    }

    pub fn exact_contact(
        &self,
        sphere: &Body,
        body: &Body,
        mesh: &CollisionMesh,
        now: f64,
    ) -> Option<(super::poly_query::Handle, u64)> {
        let child = self.child(mesh as *const CollisionMesh as usize)?;
        let order = child.exact_order?;
        let (previous, _, _) = child.last?;
        let (_, handles) =
            super::poly_query::point_convex(sphere, body, mesh, Some(previous), now)?;
        Some((handles[1], order))
    }

    fn recheck_impact(
        &mut self,
        sphere: &Body,
        body: &Body,
        mesh: &CollisionMesh,
        now: f64,
    ) -> Option<super::poly_query::Handle> {
        let child = self.child_mut(mesh as *const CollisionMesh as usize)?;
        let (previous, _, _) = child.last?;
        let (closest, handles) =
            super::poly_query::point_convex(sphere, body, mesh, Some(previous), now)?;
        child.last = Some((handles, closest.b, now));
        Some(handles[1])
    }
}

pub(super) fn rechecked_compound_sphere_impact(
    world: &mut PhysicsWorld,
    event: ScheduledEvent,
) -> Option<ContactKey> {
    let (pair, feature) = event.poly_query?;
    if pair.ledges[0] != 0 {
        return None;
    }
    let [sphere, body] = pair.bodies.map(|id| &world.bodies[&id]);
    if !matches!(body.shape, Shape::Compound(_)) {
        return None;
    }
    let mut leaves = Vec::new();
    body.shape.leaves(&mut leaves);
    let mesh = leaves.into_iter().find_map(|shape| match shape {
        Shape::Convex(mesh) if std::sync::Arc::as_ptr(mesh) as usize == pair.ledges[1] => {
            Some(mesh)
        }
        _ => None,
    })?;
    // simulate_time_event (0x100181c4) recalculates the triggering mindist
    // before testing its gap. The child ledge can move to an incident face.
    let handle = world
        .caches
        .sphere_compounds
        .get_mut(&(sphere.id, body.id))?
        .recheck_impact(sphere, body, mesh, world.clock.time_seconds)?;
    Some(ContactKey {
        feature: event.key.feature - u64::from(feature) + (handle.edge / 3) as u64,
        ..event.key
    })
}

#[derive(Clone, Default)]
pub(super) struct ConvexCompound {
    owner: Option<u32>,
    watcher: super::mindist::Lifecycle<()>,
    pub(super) pairs: std::sync::Arc<std::collections::BTreeSet<LedgePair>>,
}

impl ConvexCompound {
    pub(super) fn rebase_clock(&mut self, old_time: f64) {
        self.watcher.rebase_clock(old_time);
    }

    pub fn is_current(&self, ctx: QueryContext<'_>, a: &Body, b: &Body) -> bool {
        let (owner, other) = if ctx.broadphase.pair_owner(a.id, b.id) == Some(b.id) {
            (b, a)
        } else {
            (a, b)
        };
        self.owner == Some(owner.id) && self.watcher.compound_is_current(ctx, owner, other)
    }

    pub fn update(
        &mut self,
        ctx: QueryContext<'_>,
        poly_queue: &mut PolyQueueMap,
        poly_features: &mut PolyFeatureMap,
        invalid_convex: &mut std::collections::BTreeMap<LedgePair, u64>,
        a: &Body,
        b: &Body,
        leaves: [&[&Shape]; 2],
    ) -> &std::collections::BTreeSet<LedgePair> {
        let (owner, other) = if ctx.broadphase.pair_owner(a.id, b.id) == Some(b.id) {
            (b, a)
        } else {
            (a, b)
        };
        if self.owner.is_some_and(|prev| prev != owner.id) {
            for pair in self.pairs.iter() {
                if poly_queue
                    .remove(pair)
                    .is_some_and(|queue| queue.invalid_terminal)
                {
                    invalid_convex.remove(pair);
                }
                poly_features.remove(&(*pair, 0));
            }
            self.pairs = std::sync::Arc::default();
            self.watcher = super::mindist::Lifecycle::default();
        }
        self.owner = Some(owner.id);
        let Some(range) = self.watcher.compound_scan_range(ctx, owner, other) else {
            return &self.pairs;
        };

        // IVP_OO_Watcher's range callback (0x10037e30) visits ledges
        // within the scan sphere in create_exact_mindists (0x10016650).
        // The mask belongs to the watcher and persists between callbacks.
        let bodies = [a, b];
        let admitted = [0, 1].map(|side| {
            let body = bodies[side];
            let visitor = bodies[1 - side];
            let (origin, basis) = body.object_pose(ctx.time_seconds);
            let center = compact_vector(basis, sub(visitor.position, origin), true);
            leaves[side]
                .iter()
                .filter_map(|shape| {
                    let Shape::Convex(mesh) = shape else {
                        return None;
                    };
                    // With both single-ledge arguments null the original scans
                    // both surface roots, even when one has a single leaf.
                    // create_exact_mindists: 0x100167ac and 0x100168d1.
                    mesh.compact_bounds_intersect(center, visitor.radius() + range)
                        .then(|| std::sync::Arc::as_ptr(mesh) as usize)
                })
                .collect::<Vec<_>>()
        });
        let mut pairs = std::collections::BTreeSet::new();
        for &first in &admitted[0] {
            for &second in &admitted[1] {
                pairs.insert(LedgePair {
                    bodies: [a.id, b.id],
                    ledges: [first, second],
                });
            }
        }
        for pair in self.pairs.difference(&pairs) {
            if poly_queue
                .remove(pair)
                .is_some_and(|queue| queue.invalid_terminal)
            {
                invalid_convex.remove(pair);
            }
            poly_features.remove(&(*pair, 0));
        }
        if *self.pairs != pairs {
            self.pairs = std::sync::Arc::new(pairs);
        }
        &self.pairs
    }
}

pub(super) fn sphere_point_event(
    world: &PhysicsWorld,
    sphere: &Body,
    body: &Body,
    mesh: &CollisionMesh,
    (handle, base): (super::poly_query::Handle, f64),
    limit: f64,
) -> Option<ScheduledEvent> {
    let (elapsed, collision) = super::ccd::moving_hull_point_event(
        world,
        sphere,
        body,
        mesh.topology(),
        handle.edge,
        base,
        limit,
    )?;
    let feature = (handle.edge / 3) as u32;
    Some(ScheduledEvent {
        poly_query: Some((
            LedgePair::from_meshes([sphere.id, body.id], [None, Some(mesh)]),
            feature,
        )),
        elapsed,
        queued: ((world.clock.time_seconds + elapsed) - world.clock.last_psi_seconds) as f32,
        updated: base,
        priority: 0,
        key: ContactKey {
            a: sphere.id.min(body.id),
            b: sphere.id.max(body.id),
            feature: u64::from(feature),
            region: ContactRegion::Vertex((handle.edge % 3) as u8),
        },
        collision,
    })
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct PairStamp {
    last_psi: u64,
    next_psi: u64,
    cores: [u64; 2],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CoreStamp {
    time: u64,
    position: [u64; 3],
    velocity: [u32; 3],
    angular_velocity: [u32; 3],
    orientation: [u64; 4],
    fixed_pose: Option<([u64; 3], [u64; 4])>,
}

impl CoreStamp {
    pub fn read(body: &Body) -> Self {
        let anchor = body.linear_anchor();
        Self {
            time: anchor.time.to_bits(),
            position: anchor.position.map(f64::to_bits),
            velocity: body.velocity.map(f32::to_bits),
            angular_velocity: body.motion.core_angular().map(f32::to_bits),
            orientation: body.motion.next_orientation().map(f64::to_bits),
            fixed_pose: body.fixed.then(|| {
                (
                    body.origin().map(f64::to_bits),
                    body.orientation.map(f64::to_bits),
                )
            }),
        }
    }
}

pub(super) fn stamp(ctx: QueryContext<'_>, a: &Body, b: &Body) -> PairStamp {
    PairStamp {
        last_psi: ctx.last_psi_seconds.to_bits(),
        next_psi: ctx.next_psi_nominal.to_bits(),
        cores: [a.query_revision, b.query_revision],
    }
}

/// IVP retires the triggering distance query when the impact system
/// exhausts its push budget (0x1002441c). A later parent scan may create
/// a fresh query. Keeping the old one can enqueue a spurious rescue.
#[cold]
pub(super) fn discard_saturated_surface(world: &mut PhysicsWorld, event: ScheduledEvent) {
    let Some((pair, feature)) = event.poly_query else {
        return;
    };
    let Some(queue) = world.caches.poly_queue.get_mut(&pair) else {
        return;
    };
    if let LedgeLifecycle::Surface(lifecycle) = &mut queue.lifecycle {
        lifecycle.remove_surface_query(feature);
        // This surface query is gone. Its parent may admit a new query
        // with the same contact key before the next PSI. Release only the
        // marker just appended by solve_contacts; live queries keep theirs.
        world.exhausted_impacts.pop();
        queue
            .events
            .retain(|(_, queued)| queued.key.feature != u64::from(feature));
        queue.rechecks.retain(|&(id, _)| id != u64::from(feature));
        world.caches.poly_features.remove(&(pair, feature));
    }
}

#[cfg(test)]
#[test]
fn retiring_a_surface_releases_only_its_own_impact_limit() {
    let mut world = PhysicsWorld::new(super::WorldConfig::default()).unwrap();
    let pair = LedgePair {
        bodies: [1, 2],
        ledges: [3, 4],
    };
    let key = ContactKey {
        a: 1,
        b: 2,
        feature: 5,
        region: ContactRegion::Face,
    };
    let other = ContactKey { feature: 6, ..key };
    let event = ScheduledEvent {
        elapsed: 0.,
        queued: 0.,
        updated: 0.,
        priority: 0,
        key,
        collision: true,
        poly_query: Some((pair, 5)),
    };
    let queue = world.caches.poly_queue.get_or_insert_with(pair, || {
        Queue::new(LedgeLifecycle::Surface(Default::default()))
    });
    queue.rechecks.extend([(5, true), (6, true)]);
    world.exhausted_impacts.extend([other, key]);
    discard_saturated_surface(&mut world, event);
    assert_eq!(world.exhausted_impacts, [other]);
    let queue = world.caches.poly_queue.get_mut(&pair).unwrap();
    assert_eq!(queue.rechecks, [(6, true)]);

    // A surviving query must still be blocked for the remainder of the PSI.
    world.exhausted_impacts.push(key);
    let live = ScheduledEvent {
        poly_query: None,
        ..event
    };
    discard_saturated_surface(&mut world, live);
    assert_eq!(world.exhausted_impacts, [other, key]);
}

pub(super) fn consume(world: &mut PhysicsWorld, event: ScheduledEvent, rejected: bool) {
    let Some((pair, feature)) = event.poly_query else {
        return;
    };
    if pair.ledges[0] == 0 && pair.ledges[1] != 0 {
        if let Some(compound) = world
            .caches
            .sphere_compounds
            .get_mut(&(pair.bodies[0], pair.bodies[1]))
            && let Some(child) = compound.child_mut(pair.ledges[1])
        {
            child.recheck = true;
        } else if rejected || !event.collision {
            world.recheck_sphere_hull(pair.bodies, !event.collision);
        }
        return;
    }
    let Some(queue) = world.caches.poly_queue.get_mut(&pair) else {
        return;
    };
    queue.events.retain(|(_, queued)| {
        queued.key.feature != u64::from(feature) || queued.queued != event.queued
    });
    // Even a rejected impact can leave an exact mindist. It is rescheduled
    // with the longer retry delay, while sector changes use the short delay.
    if rejected || !event.collision {
        queue.set_recheck(u64::from(feature), !event.collision);
    }
    world.event_queue.mark_dirty(pair.bodies[0], pair.bodies[1]);
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Feature {
    Point(V),
    Edge([V; 2]),
    Face([V; 3]),
}
impl Feature {
    pub fn same_geometry(self, other: Self) -> bool {
        let coordinates = |p: V| p.map(f64::to_bits);
        match (self, other) {
            (Self::Point(a), Self::Point(b)) => coordinates(a) == coordinates(b),
            (Self::Edge(a), Self::Edge(b)) => a.map(coordinates) == b.map(coordinates),
            (Self::Face(a), Self::Face(b)) => a.map(coordinates) == b.map(coordinates),
            _ => false,
        }
    }
}
#[derive(Debug, Clone, Copy)]
pub(super) struct Closest {
    pub a: Feature,
    pub b: Feature,
    pub points: [V; 2],
    pub distance: f64,
    pub first: usize,
    pub plane: Option<V>,
}
pub(super) fn evaluate((pa, ra): (V, M), (pb, rb): (V, M), fa: Feature, fb: Feature) -> Closest {
    let wa = |p| add(pa, transform(ra, p));
    let wb = |p| add(pb, transform(rb, p));
    let point_feature = |p: V, f: Feature, world: &dyn Fn(V) -> V| match f {
        Feature::Point(q) => world(q),
        Feature::Edge(e) => {
            let [x, y] = e.map(world);
            let d = sub(y, x);
            add(x, scale(d, (dot(sub(p, x), d) / dot(d, d)).clamp(0., 1.)))
        }
        Feature::Face(v) => Triangle {
            vertices: v.map(world),
            feature: 0,
        }
        .closest(p),
    };
    let points = match (fa, fb) {
        (Feature::Point(p), f) => {
            let p = wa(p);
            [p, point_feature(p, f, &wb)]
        }
        (f, Feature::Point(p)) => {
            let p = wb(p);
            [point_feature(p, f, &wa), p]
        }
        (Feature::Edge(x), Feature::Edge(y)) => {
            let (p, q) = segment(x.map(wa), y.map(wb));
            [p, q]
        }
        _ => unreachable!("closest polyhedron features have a point or two edges"),
    };
    Closest {
        a: fa,
        b: fb,
        points,
        distance: length(sub(points[0], points[1])),
        first: 0,
        plane: None,
    }
}
fn segment(a: [V; 2], b: [V; 2]) -> (V, V) {
    let u = sub(a[1], a[0]);
    let v = sub(b[1], b[0]);
    let w = sub(a[0], b[0]);
    let aa = dot(u, u);
    let bb = dot(u, v);
    let cc = dot(v, v);
    let dd = dot(u, w);
    let ee = dot(v, w);
    let det = aa * cc - bb * bb;
    let mut s = if det > 1e-24 {
        (bb * ee - cc * dd) / det
    } else {
        0.
    };
    s = s.clamp(0., 1.);
    let mut t = (bb * s + ee) / cc;
    if t < 0. {
        t = 0.;
        s = (-dd / aa).clamp(0., 1.);
    } else if t > 1. {
        t = 1.;
        s = ((bb - dd) / aa).clamp(0., 1.);
    }
    (add(a[0], scale(u, s)), add(b[0], scale(v, t)))
}
fn point_face_distance(
    point_pose: (V, M),
    point: V,
    face_pose: (V, M),
    anchor: V,
    normal: V,
) -> Extended {
    let (point_origin, point_matrix) = point_pose;
    let position = compact_vertex_world(point_origin, point_matrix, point);
    point_face_sample_wide(position, face_pose, anchor, normal)
}

// IVP_3D_Solver_PF_COLL::get_value (ivp_mindist_event.cxx, 0x1002a9c0)
// shares this distance evaluator for ball/face and polygon point/face queries.
pub(super) fn point_face_sample(position: V, face_pose: (V, M), point: V, normal: V) -> f64 {
    store_double(point_face_sample_wide(position, face_pose, point, normal))
}

pub(super) fn point_face_sample_wide(position: V, face_pose: (V, M), point: V, normal: V) -> Extended {
    use crate::numerics::{
        add_mul_add_to_double, add_mul_to_double, dot3_to_double, multiply_to_double, sub_to_double,
    };

    let (face_origin, face_matrix) = face_pose;
    // Fast certified binary64 path for axes 0 & 1 (which spill both plane_world
    // and delta to f64) and for all three spilled world-normal components.
    let row0 = face_matrix[0];
    let row1 = face_matrix[1];
    let row2 = face_matrix[2];
    let n0 = dot3_to_double(
        [row0[0], row0[2], row0[1]],
        [normal[0], normal[2], normal[1]],
    );
    let n1 = dot3_to_double(
        [row1[0], row1[2], row1[1]],
        [normal[0], normal[2], normal[1]],
    );
    let n2 = dot3_to_double(
        [row2[1], row2[0], row2[2]],
        [normal[1], normal[0], normal[2]],
    );
    let p0 = add_mul_add_to_double(
        add_mul_to_double(multiply_to_double(row0[0], point[0]), row0[1], point[1]),
        row0[2],
        point[2],
        face_origin[0],
    );
    let p1 = add_mul_add_to_double(
        add_mul_to_double(multiply_to_double(row1[0], point[0]), row1[1], point[1]),
        row1[2],
        point[2],
        face_origin[1],
    );
    if let (Some(n0), Some(n1), Some(n2), Some(p0), Some(p1)) = (n0, n1, n2, p0, p1) {
        let d0 = sub_to_double(position[0], p0);
        let d1 = sub_to_double(position[1], p1);
        let row2_w = row2.map(load);
        let pt_w = point.map(load);
        let plane2 = wide_add(
            wide_add(
                wide_add(mul(row2_w[0], pt_w[0]), mul(row2_w[1], pt_w[1])),
                mul(row2_w[2], pt_w[2]),
            ),
            load(face_origin[2]),
        );
        let d2 = wide_sub(load(position[2]), plane2);
        let x = mul(load(d0), load(n0));
        let y = mul(load(d1), load(n1));
        let z = mul(d2, load(n2));
        return wide_add(wide_add(z, y), x);
    }
    let point = point.map(load);
    let normal = normal.map(load);
    let [x, y, z] = std::array::from_fn(|axis| {
        let point_world = load(position[axis]);
        let row = face_matrix[axis].map(load);

        // The sample keeps the plane's Z translation and subtraction on
        // the FPU stack. X and Y pass through stored doubles.
        let plane_terms = std::array::from_fn::<_, 3, _>(|i| mul(row[i], point[i]));
        let [x, y, z] = plane_terms;
        let xy = if axis == 2 {
            wide_add(x, y)
        } else {
            spill_double(wide_add(spill_double(x), y))
        };
        let plane_world = wide_add(wide_add(xy, z), load(face_origin[axis]));
        let delta = if axis == 2 {
            wide_sub(point_world, plane_world)
        } else {
            spill_double(wide_sub(point_world, spill_double(plane_world)))
        };
        let order = if axis == 2 { [1, 0, 2] } else { [0, 2, 1] };
        let [a, b, c] = order.map(|i| mul(row[i], normal[i]));
        mul(delta, spill_double(wide_add(wide_add(a, b), c)))
    });
    wide_add(wide_add(z, y), x)
}

fn in_feature_order<T: Copy>(pair: [T; 2], first: usize) -> [T; 2] {
    [pair[first], pair[1 - first]]
}

struct EdgePairPrediction {
    edges: [[V; 2]; 2],
    directions: [V; 2],
    start_normal: V,
    side: usize,
}

impl EdgePairPrediction {
    fn new(edges: [[V; 2]; 2], directions: [V; 2], poses: PosePair, plane: V) -> Self {
        let start_normal = Self::world_normal(directions, poses);
        let side = edge_pair_side(start_normal, plane);
        Self {
            edges,
            directions,
            start_normal,
            side,
        }
    }

    fn world_normal(directions: [V; 2], [(_, k), (_, l)]: PosePair) -> V {
        cross_double(
            compact_vector(k, directions[0], false),
            compact_vector(l, directions[1], false),
        )
    }

    fn distance(&self, poses: PosePair, normal: V) -> Extended {
        let [k, l] = std::array::from_fn(|i| {
            let (origin, rotation) = poses[i];
            compact_vertex_world(origin, rotation, self.edges[i][0])
        });
        let [x, y, z] = normal.map(load);
        let dot = |point: V| {
            let [px, py, pz] = point.map(load);
            wide_add(wide_add(mul(z, pz), mul(y, py)), mul(x, px))
        };
        // KK_COLL latches the numerator as f64, passes the norm squared
        // as f32 to isqrt_float, and returns the signed x87 product
        // (0x1002b5a4–0x1002b608).
        let numerator = spill_double(wide_sub(dot(k), dot(l)));
        let square = wide_add(wide_add(mul(y, y), mul(z, z)), mul(x, x));
        let inverse = super::ccd::inverse_sqrt(load(f64::from(store_single(square))), 3);
        let distance = mul(numerator, inverse);
        if self.side == 0 { -distance } else { distance }
    }
}

fn edge_pair_side([x, y, z]: V, [nx, ny, nz]: V) -> usize {
    // calc_next_event_KK projects onto the f32 contact plane in the
    // mindist, summing Y + Z before X. Zero chooses side 1
    // (0x1002b921–0x1002b98a).
    let py = ny * y;
    let pz = nz * z;
    let px = nx * x;
    let s = (py + pz) + px;
    let margin = (py.abs() + pz.abs() + px.abs()) * (16. * f64::EPSILON) + 1e-100;
    if s.is_finite() && margin.is_finite() {
        if s < -margin {
            return 0;
        }
        if s > margin {
            return 1;
        }
    }
    let projection = wide_add(
        wide_add(mul(load(ny), load(y)), mul(load(nz), load(z))),
        mul(load(nx), load(x)),
    );
    if projection < load(0.) { 0 } else { 1 }
}

#[cfg(test)]
#[test]
fn edge_pair_sign_follows_the_mindist_plane_including_zero_projection() {
    let edges = [[[0., 0., 1.], [1., 0., 1.]], [[0., 0., 0.], [0., 1., 0.]]];
    let directions = [[1., 0., 0.], [0., 1., 0.]];
    let poses = [([0.; 3], rotation([0., 0., 0., 1.])); 2];
    // Execute the same setup as 0x1002b921 and the signed sample at 0x1002b530.
    for (plane_z, side, gap) in [(-1., 0, -1.), (0., 1, 1.), (1., 1, 1.)] {
        for first in [0, 1] {
            let sign = if first == 0 { 1. } else { -1. };
            let pair = EdgePairPrediction::new(
                in_feature_order(edges, first),
                in_feature_order(directions, first),
                poses,
                [0., 0., sign * plane_z],
            );
            assert_eq!(pair.side, side);
            assert_eq!(store_double(pair.distance(poses, pair.start_normal)), gap);
        }
    }
}

fn trace_edge_sample(
    [a, b]: [&Body; 2],
    [pa, pb]: PosePair,
    edges: [[V; 2]; 2],
    time: f64,
    value: Extended,
) {
    let settings = super::trace::settings();
    if settings
        .ccd_samples
        .is_some_and(|id| id == a.id || id == b.id)
        && settings
            .collision
            .is_some_and(|t| time >= t && time < t + 0.001)
    {
        let state = |body: &Body| {
            let s = body.integration_state();
            format!(
                "{{\"last_psi_time\":{},\"inverse_interpolation_duration\":{},\"last_psi_position\":{:?},\"interpolation_velocity\":{:?},\"last_psi_orientation\":{:?},\"next_psi_orientation\":{:?}}}",
                s.last_psi_time,
                f64::from(s.inverse_interpolation_duration),
                s.last_psi_position,
                s.interpolation_velocity.map(f64::from),
                s.last_psi_orientation,
                s.next_psi_orientation
            )
        };
        eprintln!(
            "CCD_SAMPLE {{\"time\":{time},\"a\":{},\"b\":{},\"positions\":{:?},\"rotations\":{:?},\"states\":[{},{}],\"edges\":{edges:?},\"value\":{value}}}",
            a.id,
            b.id,
            [pa.0, pb.0],
            [pa.1, pb.1],
            state(a),
            state(b),
            value = store_double(value)
        );
    }
}

fn point_value(
    [(pa, ra), (pb, rb)]: PosePair,
    features: &Closest,
    face_normal: Option<V>,
    collision_normal: V,
) -> Extended {
    let wa = |p| add(pa, transform(ra, p));
    let wb = |p| add(pb, transform(rb, p));
    match (features.a, features.b) {
        (Feature::Point(p), Feature::Face(v)) => {
            point_face_distance((pa, ra), p, (pb, rb), v[0], face_normal.unwrap())
        }
        (Feature::Face(v), Feature::Point(p)) => {
            point_face_distance((pb, rb), p, (pa, ra), v[0], face_normal.unwrap())
        }
        (Feature::Point(p), Feature::Point(q)) => {
            // calc_next_event_PP copies the negative contact plane into
            // the two-point solver (0x1002be21–0x1002be6b).
            let mut points = [
                compact_vertex_world(pa, ra, p),
                compact_vertex_world(pb, rb, q),
            ];
            let direction = if features.first == 0 {
                collision_normal.map(|axis| -axis)
            } else {
                points.swap(0, 1);
                collision_normal
            };
            super::ccd::point_pair_value_wide(points[0], points[1], direction)
        }
        (Feature::Point(p), Feature::Edge(e)) => {
            let [x, y] = e.map(wb);
            load(length(cross(sub(wa(p), x), unit(sub(y, x)))))
        }
        (Feature::Edge(e), Feature::Point(p)) => {
            let [x, y] = e.map(wa);
            load(length(cross(sub(wb(p), x), unit(sub(y, x)))))
        }
        _ => unreachable!("point event requires a point"),
    }
}

#[cfg(test)]
#[test]
fn point_event_sample_stays_signed_after_crossing_the_initial_plane() {
    let basis = rotation([0., 0., 0., 1.]);
    let poses = [([0.; 3], basis), ([-0.1, 0.1, 0.], basis)];
    let plane = [-1., 0., 0.];
    for first in [0, 1] {
        let features = Closest {
            a: Feature::Point([0.; 3]),
            b: Feature::Point([0.; 3]),
            points: [[0.; 3], [0.1, 0.1, 0.]],
            distance: 0.1,
            first,
            plane: Some(plane),
        };
        let value = point_value(poses, &features, None, plane);
        assert_eq!(store_double(value).to_bits(), 0xbfbe_b852_0000_0000);
    }
}
pub(super) fn forget(
    poly_features: &mut PolyFeatureMap,
    a: &Body,
    hull: &CollisionMesh,
    b: &Body,
    surface: &CollisionMesh,
    feature: u32,
) {
    poly_features.remove(&(
        LedgePair::from_meshes([a.id, b.id], [Some(hull), Some(surface)]),
        feature,
    ));
}
type FeatureWalk = (Closest, [super::poly_query::Handle; 2]);

pub(super) fn closest(
    ctx: QueryContext<'_>,
    caches: &mut QueryCaches,
    pair: super::mindist::SurfacePair<'_>,
    triangle: &Triangle,
    poses: &PosePair,
) -> Option<FeatureWalk> {
    query_surface(
        ctx,
        &mut caches.poly_features,
        &mut caches.poly_serial,
        pair,
        triangle,
        Some(poses),
        false,
    )
    .ok()
}
pub(super) fn query_surface(
    ctx: QueryContext<'_>,
    poly_features: &mut PolyFeatureMap,
    poly_serial: &mut u64,
    pair: super::mindist::SurfacePair<'_>,
    triangle: &Triangle,
    probe_poses: Option<&PosePair>,
    invalid: bool,
) -> Result<FeatureWalk, QueryFailure> {
    let super::mindist::SurfacePair {
        a,
        hull,
        b,
        surface,
    } = pair;
    let key = (
        LedgePair::from_meshes([a.id, b.id], [Some(hull), Some(surface)]),
        triangle.feature,
    );
    let tracked = poly_features.get(&key).copied();
    let previous = tracked.map(|p| p.handles);
    // An overlap probe shares one read-only pose pair for the entire mesh.
    // Only the exact distance update publishes poses and feature handles.
    let poses = probe_poses
        .copied()
        .unwrap_or_else(|| [a, b].map(|body| body.object_pose(ctx.time_seconds)));
    let result = super::poly_query::query(a, hull, surface, triangle, previous, poses, invalid);
    let handles = match result {
        Ok((_, handles)) => Some(handles),
        Err(super::poly_query::QueryFailure::Intrusion(handles)) => handles,
        Err(_) => None,
    };
    if let Some(handles) = handles.filter(|_| probe_poses.is_none()) {
        let serial = tracked.map_or_else(
            || {
                let s = *poly_serial;
                *poly_serial += 1;
                s
            },
            |p| p.serial,
        );
        poly_features.insert(key, Tracked { handles, serial });
    }
    let (query, state) = result?;
    if super::trace::settings().query_history == Some(a.id)
        && super::trace::settings()
            .query_feature
            .is_none_or(|feature| feature == triangle.feature)
    {
        let handles = |h: [super::poly_query::Handle; 2]| {
            h.map(|v| [u64::from(v.kind), v.edge as u64, u64::from(v.first)])
        };
        eprintln!(
            "QUERY_HISTORY {{\"time\":{},\"feature\":{},\"vertices\":{:?},\"previous\":{:?},\"next\":{:?},\"position\":{:?},\"rotation\":{:?},\"distance\":{}}}",
            ctx.time_seconds,
            triangle.feature,
            triangle.vertices,
            previous
                .map(handles)
                .map(|v| v.to_vec())
                .unwrap_or_default(),
            handles(state),
            poses[0].0,
            poses[0].1,
            query.distance
        );
    }
    if super::trace::settings()
        .query
        .is_some_and(|t| ctx.time_seconds >= t && ctx.time_seconds < t + 0.00001)
    {
        eprintln!(
            "QUERY now={} a={} b={} triangle={triangle:?} old={previous:?} next={state:?} fresh={:?}",
            ctx.time_seconds,
            a.id,
            b.id,
            super::poly_query::query(a, hull, surface, triangle, None, poses, false)
        );
        eprintln!(
            "QUERY_POSE a={} position={:?} rotation={:?}",
            a.id,
            a.origin(),
            crate::rotation::matrix(a.orientation)
        );
    }
    Ok((query, state))
}
pub(super) fn closest_convex(
    ctx: QueryContext<'_>,
    caches: &mut QueryCaches,
    pair: LedgePair,
    a: &Body,
    hull_a: &CollisionMesh,
    b: &Body,
    hull_b: &CollisionMesh,
) -> Option<FeatureWalk> {
    let mut qcaches = ConvexQueryCaches {
        poly_features: &mut caches.poly_features,
        convex_walks: &mut caches.convex_walks,
        poly_serial: &mut caches.poly_serial,
    };
    query_convex(ctx, &mut qcaches, pair, [(a, hull_a), (b, hull_b)], false, false).ok()
}

type ConvexWalkResult = Result<FeatureWalk, QueryFailure>;

#[derive(Clone)]
struct ConvexWalkInput {
    previous: Option<[super::poly_query::Handle; 2]>,
    reverse: bool,
    invalid: bool,
    poses: [([u64; 3], [[u64; 3]; 3]); 2],
}

impl ConvexWalkInput {
    #[inline]
    fn poses_match(&self, poses: &[(V, M); 2]) -> bool {
        for s in 0..2 {
            let (origin, basis) = &poses[s];
            let (co, cb) = &self.poses[s];
            if origin[0].to_bits() != co[0]
                || origin[1].to_bits() != co[1]
                || origin[2].to_bits() != co[2]
            {
                return false;
            }
            for r in 0..3 {
                if basis[r][0].to_bits() != cb[r][0]
                    || basis[r][1].to_bits() != cb[r][1]
                    || basis[r][2].to_bits() != cb[r][2]
                {
                    return false;
                }
            }
        }
        true
    }

    #[inline]
    fn matches(
        &self,
        poses: &[(V, M); 2],
        previous: Option<[super::poly_query::Handle; 2]>,
        reverse: bool,
        invalid: bool,
        result: &ConvexWalkResult,
    ) -> bool {
        if self.reverse != reverse || self.invalid != invalid {
            return false;
        }
        let prev_matches = self.previous == previous
            || (!invalid && matches!(result, Ok((_, converged)) if previous == Some(*converged)));
        prev_matches && self.poses_match(poses)
    }

    #[inline]
    fn from_parts(
        poses: [(V, M); 2],
        previous: Option<[super::poly_query::Handle; 2]>,
        reverse: bool,
        invalid: bool,
    ) -> Self {
        Self {
            previous,
            reverse,
            invalid,
            poses: poses.map(|(origin, basis)| {
                (
                    origin.map(f64::to_bits),
                    basis.map(|row| row.map(f64::to_bits)),
                )
            }),
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct ConvexWalks {
    entries: FastMap<LedgePair, (ConvexWalkInput, ConvexWalkResult)>,
}

impl ConvexWalks {
    pub(super) fn clear(&mut self) {
        self.entries.clear();
    }

    pub(super) fn remove_body(&mut self, id: u32) {
        self.entries.retain(|pair, _| !pair.contains(id));
    }

    #[inline]
    fn get_or_insert(
        &mut self,
        pair: LedgePair,
        poses: [(V, M); 2],
        previous: Option<[super::poly_query::Handle; 2]>,
        reverse: bool,
        invalid: bool,
        compute: impl FnOnce() -> ConvexWalkResult,
    ) -> ConvexWalkResult {
        if self.entries.len() > 2048 {
            self.entries.clear();
        }
        match self.entries.entry(pair) {
            std::collections::hash_map::Entry::Occupied(mut slot) => {
                let (saved, result) = slot.get();
                if saved.matches(&poses, previous, reverse, invalid, result) {
                    return *result;
                }
                let computed = compute();
                *slot.get_mut() = (
                    ConvexWalkInput::from_parts(poses, previous, reverse, invalid),
                    computed,
                );
                computed
            }
            std::collections::hash_map::Entry::Vacant(slot) => {
                let computed = compute();
                slot.insert((
                    ConvexWalkInput::from_parts(poses, previous, reverse, invalid),
                    computed,
                ));
                computed
            }
        }
    }
}

struct ConvexQueryCaches<'a> {
    poly_features: &'a mut PolyFeatureMap,
    convex_walks: &'a mut ConvexWalks,
    poly_serial: &'a mut u64,
}

fn query_convex(
    ctx: QueryContext<'_>,
    caches: &mut ConvexQueryCaches<'_>,
    pair: LedgePair,
    [(a, hull_a), (b, hull_b)]: [(&Body, &CollisionMesh); 2],
    cache_result: bool,
    invalid: bool,
) -> ConvexWalkResult {
    let ConvexQueryCaches {
        poly_features,
        convex_walks,
        poly_serial,
    } = caches;
    let poly_serial = &mut **poly_serial;
    let key = (pair, 0);
    let tracked = poly_features.get(&key).copied();
    let previous = tracked.map(|entry| entry.handles);
    let time = ctx.time_seconds;
    let reverse = ctx.broadphase.pair_owner(a.id, b.id) == Some(b.id);
    let poses = [a, b].map(|body| body.query_pose(time, cache_result));
    let trace_origin = super::poly_query::walk_trace_origin(if reverse { b } else { a }, 0);
    let walk = || {
        if !reverse {
            return super::poly_query::query_convex(
                [hull_a, hull_b],
                poses,
                previous,
                invalid,
                trace_origin,
            );
        }
        super::poly_query::query_convex(
            [hull_b, hull_a],
            [poses[1], poses[0]],
            previous.map(|[a, b]| [b, a]),
            invalid,
            trace_origin,
        )
        .map(|(mut query, [second, first])| {
            std::mem::swap(&mut query.a, &mut query.b);
            query.points.swap(0, 1);
            query.first = 1 - query.first;
            query.plane = query.plane.map(|normal| normal.map(|axis| -axis));
            (query, [first, second])
        })
        .map_err(|error| match error {
            QueryFailure::Intrusion(handles) => {
                QueryFailure::Intrusion(handles.map(|[b, a]| [a, b]))
            }
            other => other,
        })
    };
    let result = if trace_origin.is_some() {
        walk()
    } else {
        // The convex feature walk is a pure function of the two poses, starting
        // handles, orientation, and invalid flag; converged Ok handles are also idempotent.
        convex_walks.get_or_insert(pair, poses, previous, reverse, invalid, walk)
    };
    if cache_result {
        let handles = match result {
            Ok((_, handles)) => Some(handles),
            Err(QueryFailure::Intrusion(handles)) if !a.fixed && !b.fixed => handles,
            Err(_) => None,
        };
        if let Some(handles) = handles
            && previous != Some(handles)
        {
            let serial = tracked.map_or_else(
                || {
                    let s = *poly_serial;
                    *poly_serial += 1;
                    s
                },
                |entry| entry.serial,
            );
            poly_features.insert(key, Tracked { handles, serial });
        }
    }
    let (query, handles) = result?;
    if super::trace::settings()
        .query_history
        .is_some_and(|id| id == a.id || id == b.id)
        && super::trace::settings()
            .collision
            .is_some_and(|t| ctx.time_seconds >= t && ctx.time_seconds < t + 0.002)
    {
        let code = |h: [super::poly_query::Handle; 2]| {
            h.map(|v| [u64::from(v.kind), v.edge as u64, u64::from(v.first)])
        };
        let poses = [
            a.query_pose(ctx.time_seconds, false),
            b.query_pose(ctx.time_seconds, false),
        ];
        let faces = |hull: &CollisionMesh| {
            let mut f = hull.triangles().to_vec();
            f.sort_by_key(|t| t.feature);
            f.into_iter().map(|t| t.vertices).collect::<Vec<_>>()
        };
        eprintln!(
            "CONVEX_QUERY {{\"time\":{},\"previous\":{:?},\"next\":{:?},\"points\":{:?},\"faces\":{:?},\"positions\":{:?},\"rotations\":{:?},\"distance\":{},\"plane\":{:?}}}",
            ctx.time_seconds,
            tracked
                .map(|p| code(p.handles))
                .map(|p| p.to_vec())
                .unwrap_or_default(),
            code(handles),
            [&hull_a.vertices, &hull_b.vertices],
            [faces(hull_a), faces(hull_b)],
            poses.map(|p| p.0),
            poses.map(|p| p.1),
            query.distance,
            query.plane.unwrap_or([0.; 3])
        );
    }
    Ok((query, handles))
}

pub(super) fn exact_convex_order(caches: &QueryCaches, pair: LedgePair) -> Option<u64> {
    caches.poly_queue.get(&pair)?.terminal_exact_order
}

pub(super) fn invalid_convex_dispatch(
    world: &mut PhysicsWorld,
    units: &[Vec<u32>],
    waking: &[u32],
) -> std::collections::BTreeMap<usize, Vec<LedgePair>> {
    let pending = &world.caches.invalid_convex;
    if pending.is_empty() {
        return Default::default();
    }
    let mut owners = std::collections::BTreeMap::new();
    for (unit, ids) in units.iter().enumerate() {
        for &id in ids {
            let body = &world.bodies[&id];
            if !body.sleeping {
                owners.insert(id, (unit, std::cmp::Reverse(body.movement.unit_rank)));
            }
        }
    }
    let mut ordered = pending
        .iter()
        .filter_map(|(&pair, &serial)| {
            // A simultaneous revival has already done the initial distance
            // query. Do not retry it during this same movement check.
            if pair.ledges.contains(&0) && pair.bodies.iter().all(|id| waking.contains(id)) {
                return None;
            }
            let owner = pair.bodies.iter().filter_map(|id| owners.get(id)).min()?;
            Some((*owner, std::cmp::Reverse(serial), pair))
        })
        .collect::<Vec<_>>();
    ordered.sort_unstable();
    let mut dispatch = std::collections::BTreeMap::<_, Vec<_>>::new();
    for ((unit, _), _, pair) in ordered {
        dispatch.entry(unit).or_default().push(pair);
    }
    dispatch
}

fn find_convex_ledge(shape: &Shape, wanted: usize) -> Option<&CollisionMesh> {
    match shape {
        Shape::Convex(mesh) if std::sync::Arc::as_ptr(mesh) as usize == wanted => Some(mesh),
        Shape::Compound(parts) => parts
            .iter()
            .find_map(|shape| find_convex_ledge(shape, wanted)),
        _ => None,
    }
}

pub(super) fn queue_movable_rescue(world: &mut PhysicsWorld, pair: LedgePair) -> crate::Result<()> {
    let [a, b] = pair.bodies.map(|id| &world.bodies[&id]);
    // A mixed sphere/polyhedron mindist always registers the sphere
    // in slot zero (0x100164a1). Its center is the impulse origin.
    let reverse = match (&a.shape, &b.shape) {
        (Shape::Sphere(_), Shape::Convex(_)) => false,
        (Shape::Convex(_), Shape::Sphere(_)) => true,
        _ => world.broadphase.pair_owner(a.id, b.id) == Some(b.id),
    };
    let sides = if reverse {
        [b, a]
    } else {
        [a, b]
    };
    let centers = sides.map(|body| body.motion.core_position);
    let impulses = super::mindist_rescue::movable_pair_impulses(
        centers,
        sides.map(|body| body.mass),
        world.environment_gravity,
        world.psi,
    );
    let now = world.clock.time_seconds;
    let mut changes = [None, None];
    for (side, body) in sides.into_iter().enumerate() {
        if body.sleeping {
            continue;
        }
        let (linear, angular) = super::mindist_rescue::impulse_changes(
            centers[0],
            impulses[side],
            body.async_push_pose(now)?,
            body.inverse_mass as f32,
            body.inverse_inertia.map(|axis| axis as f32),
        );
        changes[side] = Some((body.id, linear, angular));
    }
    let add = crate::numerics::add_single;
    for (id, linear, angular) in changes.into_iter().flatten() {
        let body = world.bodies.get_mut(&id).unwrap();
        // Both asynchronous operations call ensure_in_simulation.
        body.movement.reset_reference_times(now);
        let motion = &mut body.motion;
        for axis in 0..3 {
            motion.impact_velocity_change[axis] =
                add(motion.impact_velocity_change[axis], linear[axis]);
            motion.impact_angular_change[axis] =
                add(motion.impact_angular_change[axis], angular[axis]);
        }
        // async_add_rot_speed_object_cs is a second f32 addition.
        motion.impact_angular_change[0] = add(motion.impact_angular_change[0], world.psi as f32);
    }
    Ok(())
}

fn failed_movable_convex_query(world: &mut PhysicsWorld, pair: LedgePair) -> bool {
    let ctx = QueryContext {
        time_seconds: world.clock.time_seconds,
        last_psi_seconds: world.clock.last_psi_seconds,
        psi: world.psi,
        next_psi_nominal: world.next_psi_nominal,
        gravity: world.gravity,
        broadphase: &world.broadphase,
    };
    let [a, b] = pair.bodies.map(|id| &world.bodies[&id]);
    if a.fixed || b.fixed {
        return false;
    }
    let (Some(hull_a), Some(hull_b)) = (
        find_convex_ledge(&a.shape, pair.ledges[0]),
        find_convex_ledge(&b.shape, pair.ledges[1]),
    ) else {
        return false;
    };
    let caches = &mut world.caches;
    let mut qcaches = ConvexQueryCaches {
        poly_features: &mut caches.poly_features,
        convex_walks: &mut caches.convex_walks,
        poly_serial: &mut caches.poly_serial,
    };
    if !matches!(
        query_convex(
            ctx,
            &mut qcaches,
            pair,
            [(a, hull_a), (b, hull_b)],
            false,
            false,
        ),
        Err(QueryFailure::Intrusion(_))
    ) {
        return false;
    }
    // Preserve the directed synapses and current object poses on failure.
    let _ = query_convex(
        ctx,
        &mut qcaches,
        pair,
        [(a, hull_a), (b, hull_b)],
        true,
        false,
    );
    true
}

pub(super) fn rescue_failed_convex_event(
    world: &mut PhysicsWorld,
    event: ScheduledEvent,
) -> crate::Result<bool> {
    let Some((pair, 0)) = event.poly_query else {
        return Ok(false);
    };
    if pair.ledges.contains(&0)
        || !world.caches.poly_queue.get(&pair).is_some_and(|queue| {
            queue.terminal_exact_order.is_some() && !queue.failed_timed_recheck
        })
        || !failed_movable_convex_query(world, pair)
    {
        return Ok(false);
    }
    // The event recalculates and may push (0x100181c4, 0x10019770).
    // The intrusion branch leaves the query on the exact list and exits
    // without an impact or a replacement timer (0x100181cf).
    queue_movable_rescue(world, pair)?;
    let queue = world.caches.poly_queue.get_mut(&pair).unwrap();
    queue.failed_timed_recheck = true;
    queue.events.clear();
    queue.rechecks.clear();
    world.failed_convex_events.push(pair);
    world.event_queue.mark_dirty(pair.bodies[0], pair.bodies[1]);
    Ok(true)
}

pub(super) fn refresh_failed_convex_events(world: &mut PhysicsWorld) -> crate::Result<()> {
    let mut pending = std::mem::take(&mut world.failed_convex_events);
    pending.retain(|pair| {
        world
            .caches
            .poly_queue
            .get(pair)
            .is_some_and(|queue| queue.failed_timed_recheck)
    });
    // IVP's post-integration manager walks exact queries newest first.
    // set_current_time advances the time code even for a tied timestamp
    // (0x100138f0), so this PSI must recalculate the earlier failure.
    pending.sort_unstable_by_key(|pair| {
        std::cmp::Reverse(world.caches.poly_queue[pair].terminal_exact_order)
    });
    pending.dedup();
    for pair in pending {
        let failed = failed_movable_convex_query(world, pair);
        if failed {
            queue_movable_rescue(world, pair)?;
        }
        let serial = failed.then(|| world.caches.next_serial());
        let queue = world.caches.poly_queue.get_mut(&pair).unwrap();
        queue.failed_timed_recheck = false;
        queue.stamp = None;
        if let Some(serial) = serial {
            // recalc_all_exact_mindists reaches exact_mindist_went_invalid
            // from the manager (0x10013dd3, 0x10017861, 0x100187c5).
            world.caches.invalid_convex.insert(pair, serial);
            queue.invalid_terminal = true;
            queue.terminal_exact_order = None;
        }
        world.event_queue.mark_dirty(pair.bodies[0], pair.bodies[1]);
    }
    Ok(())
}

pub(super) fn recheck_failed_convex_after_impact(
    world: &mut PhysicsWorld,
    pushed: &[u32],
) -> crate::Result<()> {
    let mut pending = world
        .failed_convex_events
        .iter()
        .filter_map(|&pair| {
            let core_order = pushed.iter().rev().position(|&id| pair.contains(id))?;
            let queue = world.caches.poly_queue.get(&pair)?;
            queue.failed_timed_recheck.then_some((
                core_order,
                std::cmp::Reverse(queue.terminal_exact_order),
                pair,
            ))
        })
        .collect::<Vec<_>>();
    if pending.is_empty() {
        return Ok(());
    }
    pending.sort_unstable();
    pending.dedup();

    // After committing the impacted cores and their hulls, the DLL visits
    // pushed cores in reverse insertion order (0x10024bae–0x10024c02).
    // Each first visit stamps that core, then walks exact synapses newest
    // first. The other endpoint skips the pair once both stamps match
    // (0x1000d93f, 0x10009635–0x10009647).
    world.try_refresh_proximities()?;
    for (_, _, pair) in pending {
        if !world.caches.poly_queue.contains_key(&pair) {
            continue;
        }
        if failed_movable_convex_query(world, pair) {
            queue_movable_rescue(world, pair)?;
        } else {
            let queue = world.caches.poly_queue.get_mut(&pair).unwrap();
            queue.failed_timed_recheck = false;
            // A successful impact recheck schedules with the long delay and
            // leaves the exact synapses linked (0x10009654–0x1000965a).
            queue.set_recheck(0, false);
            world.event_queue.mark_dirty(pair.bodies[0], pair.bodies[1]);
        }
    }
    let queues = &world.caches.poly_queue;
    world.failed_convex_events.retain(|pair| {
        queues
            .get(pair)
            .is_some_and(|queue| queue.failed_timed_recheck)
    });
    Ok(())
}

pub(super) fn recheck_invalid_convex(
    world: &mut PhysicsWorld,
    pair: LedgePair,
) -> crate::Result<()> {
    let ctx = QueryContext {
        time_seconds: world.clock.time_seconds,
        last_psi_seconds: world.clock.last_psi_seconds,
        psi: world.psi,
        next_psi_nominal: world.next_psi_nominal,
        gravity: world.gravity,
        broadphase: &world.broadphase,
    };
    let [a, b] = pair.bodies.map(|id| &world.bodies[&id]);
    if !(a.collision_enabled && b.collision_enabled && world.broadphase.contains(a.id, b.id)) {
        return Ok(());
    }
    if pair.ledges.contains(&0) {
        let [sphere, hull] = if pair.ledges[0] == 0 {
            [a.id, b.id]
        } else {
            [b.id, a.id]
        };
        return world.recheck_invalid_sphere(pair, sphere, hull);
    }
    let hull_a =
        find_convex_ledge(&a.shape, pair.ledges[0]).expect("invalid query lost its first ledge");
    let hull_b =
        find_convex_ledge(&b.shape, pair.ledges[1]).expect("invalid query lost its second ledge");
    let caches = &mut world.caches;
    let mut qcaches = ConvexQueryCaches {
        poly_features: &mut caches.poly_features,
        convex_walks: &mut caches.convex_walks,
        poly_serial: &mut caches.poly_serial,
    };
    let result = query_convex(
        ctx,
        &mut qcaches,
        pair,
        [(a, hull_a), (b, hull_b)],
        true,
        true,
    );
    match result {
        Ok((closest, _)) => {
            world.caches.invalid_convex.remove(&pair);
            let serial = world.caches.next_serial();
            // The next exact update follows the promoted query's saved
            // feature handles and creates its new event.
            let queue = world.caches.poly_queue.get_mut(&pair).unwrap();
            queue.invalid_terminal = false;
            queue.stamp = None;
            let LedgeLifecycle::Terminal(lifecycle) = &mut queue.lifecycle else {
                unreachable!()
            };
            lifecycle.promote_invalid_terminal(closest);
            queue.terminal_exact_order = Some(serial);
            world.event_queue.mark_dirty(pair.bodies[0], pair.bodies[1]);
        }
        Err(QueryFailure::Intrusion(_)) => queue_movable_rescue(world, pair)?,
        Err(QueryFailure::Backside) => (),
    }
    Ok(())
}

pub(super) fn sweep_convex(
    ctx: QueryContext<'_>,
    caches: &mut QueryCaches,
    a: &Body,
    hull_a: &CollisionMesh,
    b: &Body,
    hull_b: &CollisionMesh,
    limit: f64,
) -> Option<ScheduledEvent> {
    let pair = LedgePair::from_meshes([a.id, b.id], [Some(hull_a), Some(hull_b)]);
    let QueryCaches {
        poly_queue,
        poly_features,
        convex_walks,
        invalid_convex,
        poly_serial,
        ..
    } = caches;
    let mut sweep_caches = TerminalSweepCaches {
        poly_queue,
        poly_features,
        invalid_convex,
        poly_serial,
    };
    terminal_sweep(
        ctx,
        &mut sweep_caches,
        [a, b],
        pair,
        limit,
        |poly_features, serial| {
            let mut qcaches = ConvexQueryCaches {
                poly_features,
                convex_walks,
                poly_serial: serial,
            };
            query_convex(
                ctx,
                &mut qcaches,
                pair,
                [(a, hull_a), (b, hull_b)],
                true,
                false,
            )
            .map(|(query, _)| query)
        },
        |poly_features, features, small| {
            let tracked = poly_features[&(pair, 0)];
            let hulls = [hull_a, hull_b];
            predict_one(
                ctx,
                [a, b],
                hulls.map(CollisionMesh::triangles),
                features,
                PredictionMeta {
                    pair,
                    feature: 0,
                    priority: tracked.serial,
                    small_delay: small,
                },
                || std::array::from_fn(|side| (hulls[side].topology(), tracked.handles[side].edge)),
            )
        },
    )
}

pub(super) fn sweep_spheres(
    ctx: QueryContext<'_>,
    caches: &mut QueryCaches,
    a: &Body,
    b: &Body,
    radius: f32,
    limit: f64,
) -> Option<ScheduledEvent> {
    // IVP_ST_BALL pairs use the same terminal mindist lifecycle as other
    // ledges. The event dispatch table selects next_event_BB (0x1002d8cb).
    let pair = LedgePair::from_meshes([a.id, b.id], [None, None]);
    let key = ContactKey {
        a: a.id,
        b: b.id,
        feature: 0,
        region: ContactRegion::Face,
    };
    let (first, second) = if a.entity_address >= b.entity_address {
        (a, b)
    } else {
        (b, a)
    };
    let QueryCaches {
        poly_queue,
        poly_features,
        invalid_convex,
        poly_serial,
        ..
    } = caches;
    let mut sweep_caches = TerminalSweepCaches {
        poly_queue,
        poly_features,
        invalid_convex,
        poly_serial,
    };
    terminal_sweep(
        ctx,
        &mut sweep_caches,
        [first, second],
        pair,
        limit,
        |_, _| {
            Ok(super::ccd::sphere_pair_query(
                first,
                second,
                radius,
                ctx.time_seconds,
            ))
        },
        |_, features, small| {
            let time = super::ccd::sphere_event(
                super::ccd::SweepClock::from_query(ctx),
                first,
                second,
                radius,
                &features,
                small,
            )?;
            Some(ScheduledEvent {
                poly_query: Some((pair, 0)),
                collision: true,
                elapsed: time - ctx.time_seconds,
                queued: (time - ctx.last_psi_seconds) as f32,
                updated: ctx.time_seconds,
                priority: 0,
                key,
            })
        },
    )
}

struct TerminalSweepCaches<'a> {
    poly_queue: &'a mut PolyQueueMap,
    poly_features: &'a mut PolyFeatureMap,
    invalid_convex: &'a mut std::collections::BTreeMap<LedgePair, u64>,
    poly_serial: &'a mut u64,
}

fn terminal_sweep(
    ctx: QueryContext<'_>,
    caches: &mut TerminalSweepCaches<'_>,
    [a, b]: [&Body; 2],
    pair: LedgePair,
    limit: f64,
    mut query: impl FnMut(&mut PolyFeatureMap, &mut u64) -> Result<Closest, QueryFailure>,
    predict: impl FnOnce(&PolyFeatureMap, Closest, bool) -> Option<ScheduledEvent>,
) -> Option<ScheduledEvent> {
    let TerminalSweepCaches {
        poly_queue,
        poly_features,
        invalid_convex,
        poly_serial,
    } = caches;
    let poly_serial = &mut **poly_serial;
    let current = stamp(ctx, a, b);
    if let Some(queue) = poly_queue.get(&pair) {
        if queue.invalid_terminal || queue.failed_timed_recheck {
            return None;
        }
        if queue.stamp.as_ref() == Some(&current) && queue.rechecks.is_empty() {
            return terminal_event_in_window(queue, ctx.time_seconds, limit);
        }
    }
    let queue = poly_queue.get_or_insert_with(pair, || {
        Queue::new(LedgeLifecycle::Terminal(Default::default()))
    });
    let small = queue.stamp.as_ref() == Some(&current) && queue.recheck_value(0) == Some(true);
    // The bulk PSI refresh permits exact-to-hull conversion (0x1001777f).
    // Sector callbacks and updates after impact leave the exact query
    // attached when it is out of range (0x1001821a and 0x1000965a).
    let bulk_psi = ctx.time_seconds == ctx.last_psi_seconds
        && queue.stamp.as_ref().map(|stamp| stamp.last_psi) != Some(current.last_psi);
    queue.stamp = Some(current);
    queue.rechecks.clear();
    queue.events.clear();
    let LedgeLifecycle::Terminal(lifecycle) = &mut queue.lifecycle else {
        unreachable!()
    };
    let mut intrusion = false;
    let features = lifecycle.update_terminal(ctx, a, b, bulk_psi, || {
        match query(poly_features, poly_serial) {
            Ok(closest) => Some(closest),
            Err(error) => {
                intrusion = matches!(error, QueryFailure::Intrusion(_));
                None
            }
        }
    });
    if intrusion && !a.fixed && !b.fixed {
        // insert_invalid_mindist prepends synapses to both objects.
        let serial = *poly_serial;
        *poly_serial += 1;
        invalid_convex.insert(pair, serial);
        queue.invalid_terminal = true;
        queue.terminal_exact_order = None;
        return None;
    }
    // IVP_Synapse_Real::insert_exact_synapse_in_object prepends each
    // newly admitted exact synapse (ivp_mindist_macros.hxx, 0x10016fc1).
    if lifecycle.is_exact(0) {
        queue.terminal_exact_order.get_or_insert_with(|| {
            let s = *poly_serial;
            *poly_serial += 1;
            s
        });
    } else {
        queue.terminal_exact_order = None;
    }
    if let Some(event) =
        features.and_then(|features| predict(poly_features, features, small || bulk_psi))
    {
        queue
            .events
            .push((ctx.last_psi_seconds + f64::from(event.queued), event));
    }
    terminal_event_in_window(queue, ctx.time_seconds, limit)
}

pub(super) fn cached_terminal_event(
    ctx: QueryContext<'_>,
    poly_queue: &PolyQueueMap,
    a: &Body,
    b: &Body,
    pair: LedgePair,
    limit: f64,
) -> Option<Option<ScheduledEvent>> {
    let queue = poly_queue.get(&pair)?;
    if queue.invalid_terminal || queue.failed_timed_recheck {
        return Some(None);
    }
    (queue.rechecks.is_empty() && queue.stamp.as_ref() == Some(&stamp(ctx, a, b)))
        .then(|| terminal_event_in_window(queue, ctx.time_seconds, limit))
}

fn terminal_event_in_window(queue: &Queue, now: f64, limit: f64) -> Option<ScheduledEvent> {
    let mut best = None;
    for &(at, mut event) in &queue.events {
        event.elapsed = at - now;
        if event.elapsed >= 0. && event.elapsed <= limit {
            ScheduledEvent::consider(&mut best, event);
        }
    }
    best
}
pub(super) fn sweep(
    ctx: QueryContext<'_>,
    caches: &mut QueryCaches,
    surface_pair: super::mindist::SurfacePair<'_>,
    limit: f64,
    rescues: &mut Vec<(u32, [f32; 3])>,
    dispatch: Option<&mut super::mindist::HullDispatch>,
) -> Option<ScheduledEvent> {
    let super::mindist::SurfacePair {
        a,
        hull,
        b,
        surface,
    } = surface_pair;
    let resuming = dispatch.as_ref().is_some_and(|d| d.resuming);
    let stamp = stamp(ctx, a, b);
    let pair = LedgePair::from_meshes([a.id, b.id], [Some(hull), Some(surface)]);
    let QueryCaches {
        poly_queue,
        poly_features,
        poly_serial,
        surface_serial,
        ..
    } = caches;
    let revival = ctx.broadphase.pair_revived_at(a.id, b.id);
    if let Some(queue) = poly_queue.get(&pair) {
        let revival_changed = revival.is_some() && queue.revival != revival;
        if !resuming
            && !revival_changed
            && queue.stamp.as_ref() == Some(&stamp)
            && queue.rechecks.is_empty()
        {
            return surface_event_in_window(queue, ctx.time_seconds, limit);
        }
    }
    let queue = poly_queue.get_or_insert_with(pair, || {
        Queue::new(LedgeLifecycle::Surface(Default::default()))
    });
    let LedgeLifecycle::Surface(lifecycle) = &mut queue.lifecycle else {
        unreachable!()
    };
    if revival.is_some() && queue.revival != revival {
        queue.revival = revival;
        queue.stamp = None;
        *lifecycle = super::mindist::Lifecycle::reviving();
    }
    if resuming || queue.stamp.as_ref() != Some(&stamp) {
        queue.stamp = Some(stamp);
        queue.rechecks.clear();
        let mut keep_events = Vec::new();
        let mut state = super::mindist::SurfaceSweepState {
            poly_features,
            poly_serial,
            surface_serial,
            rescues,
            keep_events: &mut keep_events,
            dispatch,
        };
        let mut next: Vec<_> = predictions(ctx, surface_pair, lifecycle, false, None, &mut state)
            .into_iter()
            .map(|event| (ctx.last_psi_seconds + f64::from(event.queued), event))
            .collect();
        if !keep_events.is_empty() {
            next.extend(queue.events.iter().copied().filter(|(at, event)| {
                *at >= ctx.time_seconds && keep_events.contains(&event.key.feature)
            }));
        }
        if resuming {
            // The first pass has already updated exact contacts. Keep their
            // events unless a parent scan removed the underlying triangle.
            next.extend(queue.events.iter().copied().filter(|(at, event)| {
                *at >= ctx.time_seconds && lifecycle.is_exact(event.key.feature as u32)
            }));
            next.sort_by_key(|(_, event)| std::cmp::Reverse(event.priority));
        }
        queue.events = next;
    } else {
        for (feature, short_delay) in std::mem::take(&mut queue.rechecks) {
            queue
                .events
                .retain(|(_, event)| event.key.feature != feature);
            let mut keep_events = Vec::new();
            let mut state = super::mindist::SurfaceSweepState {
                poly_features,
                poly_serial,
                surface_serial,
                rescues,
                keep_events: &mut keep_events,
                dispatch: None,
            };
            queue.events.extend(
                predictions(
                    ctx,
                    surface_pair,
                    lifecycle,
                    short_delay,
                    Some(feature),
                    &mut state,
                )
                .into_iter()
                .map(|event| (ctx.last_psi_seconds + f64::from(event.queued), event)),
            );
        }
    }
    surface_event_in_window(queue, ctx.time_seconds, limit)
}

pub(super) fn cached_surface_event(
    ctx: QueryContext<'_>,
    poly_queue: &PolyQueueMap,
    hull: &Body,
    surface: &Body,
    pair: LedgePair,
    limit: f64,
) -> Option<Option<ScheduledEvent>> {
    let queue = poly_queue.get(&pair)?;
    let revival = ctx.broadphase.pair_revived_at(hull.id, surface.id);
    (queue.rechecks.is_empty()
        && (revival.is_none() || queue.revival == revival)
        && queue.stamp.as_ref() == Some(&stamp(ctx, hull, surface)))
    .then(|| surface_event_in_window(queue, ctx.time_seconds, limit))
}

fn surface_event_in_window(queue: &Queue, now: f64, limit: f64) -> Option<ScheduledEvent> {
    let mut best = None;
    for &(at, mut event) in &queue.events {
        event.elapsed = at - now;
        if event.elapsed >= 0. && event.elapsed <= limit {
            if best.is_some_and(|other: ScheduledEvent| {
                other.queued == event.queued && other.updated == event.updated
            }) {
                // The time queue inserts equal timestamps before existing
                // entries, including when two sectors recalculate at once.
                best = Some(event);
            } else {
                ScheduledEvent::consider(&mut best, event);
            }
        }
    }
    best
}
#[derive(Clone, Copy)]
struct PredictionMeta {
    pair: LedgePair,
    feature: u32,
    priority: u64,
    small_delay: bool,
}

fn predictions(
    ctx: QueryContext<'_>,
    surface_pair: super::mindist::SurfacePair<'_>,
    lifecycle: &mut super::mindist::Lifecycle,
    small_delay: bool,
    only: Option<u64>,
    state: &mut super::mindist::SurfaceSweepState<'_>,
) -> Vec<ScheduledEvent> {
    let super::mindist::SurfacePair {
        a,
        hull,
        b,
        surface,
    } = surface_pair;
    let start = ctx.time_seconds;
    let sa = a.collision_speeds();
    let sb = b.collision_speeds();
    // Linear and angular speed bounds are nonnegative. Only their
    // zero test is needed before updating the per-triangle candidates.
    if sa.0 == 0. && sb.0 == 0. && sa.2 == 0. && sb.2 == 0. {
        return vec![];
    }
    let mut events = Vec::new();
    let pair = LedgePair::from_meshes([a.id, b.id], [Some(hull), Some(surface)]);
    for (triangle, features, priority) in lifecycle.update(ctx, surface_pair, only, state) {
        let reverse = Triangle {
            vertices: [
                triangle.vertices[1],
                triangle.vertices[0],
                triangle.vertices[2],
            ],
            feature: triangle.feature,
        };
        let feature_topologies = || {
            let key = (pair, triangle.feature);
            let [a, b] = state.poly_features[&key].handles;
            let terminal = TopologyView::terminal(&triangle, surface.terminal_geometry(&triangle));
            [(hull.topology(), a.edge), (terminal, b.edge)]
        };
        if let Some(event) = predict_one(
            ctx,
            [a, b],
            [hull.triangles(), &[triangle, reverse]],
            features,
            PredictionMeta {
                pair,
                feature: triangle.feature,
                priority,
                small_delay,
            },
            feature_topologies,
        ) {
            events.push(event);
        }
    }
    // Bulk updates visit the exact mindist list from newest to oldest.
    events.sort_by_key(|event| std::cmp::Reverse(event.priority));
    if super::trace::settings()
        .collision
        .is_some_and(|t| start >= t && start < t + 0.02)
    {
        eprintln!(
            "POLY_QUEUE now={start} a={} b={} speeds={sa:?},{sb:?} deviations={},{} radii={},{} events={:?}",
            a.id,
            b.id,
            a.surface_deviation,
            b.surface_deviation,
            a.radius(),
            b.radius(),
            events
                .iter()
                .map(|e| (
                    e.key.feature,
                    surface.ledge_ranks()[&(e.key.feature as u32)],
                    e.priority,
                    ctx.last_psi_seconds + f64::from(e.queued)
                ))
                .collect::<Vec<_>>()
        );
    }
    events
}
fn predict_one<'a>(
    ctx: QueryContext<'_>,
    [a, b]: [&Body; 2],
    [faces_a, faces_b]: [&[Triangle]; 2],
    features: Closest,
    meta: PredictionMeta,
    feature_topologies: impl FnOnce() -> [(TopologyView<'a>, usize); 2],
) -> Option<ScheduledEvent> {
    let PredictionMeta {
        pair,
        feature,
        priority,
        small_delay,
    } = meta;
    let start = ctx.time_seconds;
    let limit = ctx.last_psi_seconds + ctx.psi - start;
    let small_delay = small_delay || start == ctx.last_psi_seconds;
    let sa = a.collision_speeds();
    let sb = b.collision_speeds();
    let length = f64::from(features.distance as f32);
    let end = ctx.last_psi_seconds + ctx.psi;
    let normal = features.plane.unwrap_or_else(|| {
        unit(sub(features.points[0], features.points[1])).map(|v| f64::from(v as f32))
    });
    let projected = projected_speed(a, b, normal, sa, sb);
    // update_exact_mindist_events admits the pair before constructing
    // the feature solver (0x10017a87–0x10017aa4).
    if projected < 1e-19
        || load(length)
            >= wide_add(
                load(super::COLLISION_DISTANCE),
                mul(load(end - start), load(projected)),
            )
    {
        return None;
    }
    let speed = store_double(wide_add(
        wide_add(load(f64::from(sb.0)), load(f64::from(sa.0))),
        wide_add(load(f64::from(sa.2)), load(f64::from(sb.2))),
    ));
    if speed <= 0. {
        return None;
    }
    // calc_next_event_KK (0x1002b690) prepares both local directions
    // once before the collision and sector solvers reuse them.
    let edges = match (features.a, features.b) {
        (Feature::Edge(a), Feature::Edge(b)) => Some([a, b]),
        _ => None,
    };
    // calc_next_event_PF prepares the normal once at 0x1002b003–0x1002b012.
    // The collision and sector solvers share that local plane.
    let point_face = matches!(
        (features.a, features.b),
        (Feature::Point(_), Feature::Face(_)) | (Feature::Face(_), Feature::Point(_))
    );
    let point_pair = match (features.a, features.b) {
        (Feature::Point(p), Feature::Point(q)) => Some([p, q]),
        _ => None,
    };
    let topologies =
        (point_face || edges.is_some() || point_pair.is_some()).then(feature_topologies);
    let face_normal = point_face.then(|| {
        let (topology, edge) = topologies.unwrap()[1 - features.first];
        topology.face_normal(edge)
    });
    let bodies = [a, b];
    let start_poses = (!point_face).then(|| bodies.map(|body| body.object_pose(start)));
    let order = features.first;
    let edge_pair = edges.map(|edges| {
        let directions = topologies
            .unwrap()
            .map(|(topology, edge)| topology.normalized_edge_direction(edge));
        let plane = if order == 0 {
            normal
        } else {
            normal.map(|axis| -axis)
        };
        EdgePairPrediction::new(
            in_feature_order(edges, order),
            in_feature_order(directions, order),
            in_feature_order(start_poses.unwrap(), order),
            plane,
        )
    });
    let initial = if point_face {
        // For polygon/face the extra radius is zero. The original
        // brackets from the stored mindist length (0x1002b072–0x1002b083)
        // and samples the directed plane without flipping its sign.
        load(length)
    } else if let Some(pair) = &edge_pair {
        let poses = start_poses.unwrap();
        let distance = pair.distance(in_feature_order(poses, order), pair.start_normal);
        trace_edge_sample(
            bodies,
            poses,
            in_feature_order(pair.edges, order),
            start,
            distance,
        );
        distance
    } else {
        point_value(start_poses.unwrap(), &features, None, normal)
    };
    let edge = match (features.a, features.b) {
        (Feature::Point(point), Feature::Edge(edge)) => Some((0, point, edge)),
        (Feature::Edge(edge), Feature::Point(point)) => Some((1, point, edge)),
        _ => None,
    }
    .map(|(point_side, local_point, edge)| {
        let poses = start_poses.unwrap();
        let (origin, rotation) = poses[point_side];
        let point = add(origin, transform(rotation, local_point));
        let distance = super::ccd::EdgeDistance::new(
            point,
            edge,
            poses[1 - point_side],
            super::COLLISION_DISTANCE,
        );
        (point_side, local_point, distance)
    });
    let raster = RasterPoses::new(bodies);
    let sample = |time, index| {
        let poses = raster.at(time, index);
        if let Some((point_side, local_point, distance)) = &edge {
            let (origin, rotation) = poses[*point_side];
            let point = add(origin, transform(rotation, *local_point));
            load(distance.sample(point, poses[1 - *point_side]))
        } else if let Some(pair) = &edge_pair {
            let ordered = in_feature_order(poses, order);
            let distance = pair.distance(
                ordered,
                EdgePairPrediction::world_normal(pair.directions, ordered),
            );
            trace_edge_sample(
                bodies,
                poses,
                in_feature_order(pair.edges, order),
                time,
                distance,
            );
            distance
        } else {
            point_value(poses, &features, face_normal, normal)
        }
    };
    let collision = super::ccd::collision_event_sampled(
        start,
        end,
        super::COLLISION_DISTANCE,
        f64::from(0.001_f32),
        projected,
        initial,
        &sample,
    );
    let mut selected = collision.filter(|t| *t <= end).map(|t| (t, true));
    if let Some(points) = point_pair {
        let limit = selected.map_or(end, |event| event.0);
        if let Some(time) = point_pair_sector(
            &raster,
            topologies.unwrap(),
            points,
            features,
            [start, limit],
            start_poses.unwrap(),
            speed,
            [sa, sb],
        ) {
            selected = Some((time, false));
        }
    }
    let max_omega = store_double(wide_add(load(f64::from(sa.1)), load(f64::from(sb.1))));
    if let Some(normal) = face_normal {
        let point = features.first;
        if let Some(time) = face_sector(
            &raster,
            point,
            topologies.unwrap()[point],
            length,
            normal,
            start,
            selected.map_or(end, |v| v.0),
            max_omega,
        ) {
            selected = Some((time, false));
        }
    }
    if let Some(time) = point_edge_sector(
        ctx,
        a,
        faces_a,
        b,
        faces_b,
        &features,
        selected.map_or(end, |v| v.0),
        speed,
    ) {
        selected = Some((time, false));
    }
    if let Some(time) = edge_pair.as_ref().and_then(|pair| {
        edge_sector(
            &raster,
            topologies.unwrap(),
            order,
            pair,
            start_poses.unwrap(),
            start,
            selected.map_or(end, |v| v.0),
            max_omega,
        )
    }) {
        selected = Some((time, false));
    }
    // The solver chooses a collision or sector event before the queue's
    // minimum delay is applied. Delaying the collision first allows a
    // later sector transition to incorrectly replace an immediate impact.
    if let Some((time, is_collision)) = &mut selected {
        if *time - start < 1e-6 {
            let small = small_delay && *is_collision;
            let gap = wide_sub(load(length), load(f64::from(0.001_f32)));
            let delay = if gap >= load(1e-12) {
                let factor = if small { 0.1_f32 } else { 1. };
                let epsilon = if small { 1e-7_f32 } else { 1e-4_f32 };
                wide_add(
                    mul(load(f64::from(factor)), gap) / load(speed),
                    mul(load(f64::from(epsilon)), load(ctx.psi)),
                )
            } else {
                mul(
                    load(f64::from(if small { 1e-5_f32 } else { 1e-3_f32 })),
                    load(ctx.psi),
                )
            };
            *time = store_double(wide_add(load(start), delay));
        }
    }
    if super::trace::settings()
        .collision
        .is_some_and(|t| start >= t && start < t + 0.002)
    {
        eprintln!(
            "POLY_FEATURE now={start} a={} b={} triangle={} small={small_delay} speeds={sa:?},{sb:?} speed={speed} projected={projected} initial={initial} features={features:?} event={selected:?}",
            a.id, b.id, feature
        );
    }
    if let Some((time, is_collision)) = selected {
        let elapsed = time - start;
        if elapsed > 0. && elapsed <= limit {
            return Some(ScheduledEvent {
                poly_query: Some((pair, feature)),
                elapsed,
                queued: ((start + elapsed) - ctx.last_psi_seconds) as f32,
                updated: ctx.time_seconds,
                priority,
                collision: is_collision,
                key: ContactKey {
                    a: a.id.min(b.id),
                    b: a.id.max(b.id),
                    feature: u64::from(feature),
                    region: ContactRegion::Face,
                },
            });
        }
    }
    None
}
#[inline]
fn projected_speed_fast(
    a_vel: [f32; 3],
    b_vel: [f32; 3],
    normal: V,
    sa: (f32, f32, f32, [f32; 3]),
    sb: (f32, f32, f32, [f32; 3]),
) -> Option<f64> {
    #[cfg(all(
        target_arch = "x86_64",
        not(all(
            target_feature = "avx2",
            target_feature = "fma",
            target_feature = "bmi2",
            target_feature = "lzcnt"
        ))
    ))]
    if crate::numerics::has_x86_v3() {
        // SAFETY: Runtime check confirmed AVX2 + FMA + BMI2 + LZCNT availability.
        return unsafe { projected_speed_fast_v3(a_vel, b_vel, normal, sa, sb) };
    }
    projected_speed_fast_impl::<false>(a_vel, b_vel, normal, sa, sb)
}

#[cfg(all(
    target_arch = "x86_64",
    not(all(
        target_feature = "avx2",
        target_feature = "fma",
        target_feature = "bmi2",
        target_feature = "lzcnt"
    ))
))]
#[target_feature(enable = "avx2,fma,bmi2,lzcnt")]
unsafe fn projected_speed_fast_v3(
    a_vel: [f32; 3],
    b_vel: [f32; 3],
    normal: V,
    sa: (f32, f32, f32, [f32; 3]),
    sb: (f32, f32, f32, [f32; 3]),
) -> Option<f64> {
    projected_speed_fast_impl::<true>(a_vel, b_vel, normal, sa, sb)
}

#[inline(always)]
fn projected_speed_fast_impl<const HW_FMA: bool>(
    a_vel: [f32; 3],
    b_vel: [f32; 3],
    normal: V,
    sa: (f32, f32, f32, [f32; 3]),
    sb: (f32, f32, f32, [f32; 3]),
) -> Option<f64> {
    use crate::numerics::{certify_double_sum, two_prod_err_opt, two_sum};

    #[inline(always)]
    fn dd_add(ah: f64, al: f64, bh: f64, bl: f64) -> (f64, f64) {
        let (sh, se) = two_sum(ah, bh);
        two_sum(sh, se + (al + bl))
    }
    #[inline(always)]
    fn dd_mul<const HW_FMA: bool>(ah: f64, al: f64, bh: f64, bl: f64) -> (f64, f64) {
        let ph = ah * bh;
        let pe = two_prod_err_opt::<HW_FMA>(ah, bh, ph) + (ah * bl + al * bh);
        two_sum(ph, pe)
    }
    #[inline(always)]
    fn dd_dot<const HW_FMA: bool>(n: V, v: [f32; 3]) -> Option<(f64, f64, f64)> {
        if v.iter().all(|x| x.to_bits() == 0) {
            return Some((0., 0., 0.));
        }
        let v0 = f64::from(v[0]);
        let v1 = f64::from(v[1]);
        let v2 = f64::from(v[2]);
        let p2 = n[2] * v2;
        let p1 = n[1] * v1;
        let p0 = n[0] * v0;
        let abs = p2.abs() + p1.abs() + p0.abs();
        if !abs.is_finite() || abs > 1e100 {
            return None;
        }
        let e2 = two_prod_err_opt::<HW_FMA>(n[2], v2, p2);
        let e1 = two_prod_err_opt::<HW_FMA>(n[1], v1, p1);
        let e0 = two_prod_err_opt::<HW_FMA>(n[0], v0, p0);
        let (s21, et1) = two_sum(p2, p1);
        let (sh, et2) = two_sum(s21, p0);
        let sl = (et1 + et2) + ((e2 + e1) + e0);
        Some((sh, sl, abs + s21.abs() + sh.abs()))
    }
    #[inline(always)]
    fn dd_rot<const HW_FMA: bool>(
        proj_h: f64,
        proj_l: f64,
        proj_abs: f64,
        surf: f32,
    ) -> Option<(f64, f64, f64)> {
        if !surf.is_finite() {
            return None;
        }
        if surf == 0. {
            return (proj_h.abs() < 0.999999).then_some((f64::from(surf), 0., 0.));
        }
        let (p2h, p2l) = dd_mul::<HW_FMA>(proj_h, proj_l, proj_h, proj_l);
        let (rad_h, rad_l) = dd_add(f64::from(1.001_f32), 0.0, -p2h, -p2l);
        if !(rad_h >= 1e-4 && rad_h < 1e10) {
            return None;
        }
        let rh = rad_h.sqrt();
        let (r2h, r2l) = dd_mul::<HW_FMA>(rh, 0.0, rh, 0.0);
        let rl = ((rad_h - r2h) + (rad_l - r2l)) / (2.0 * rh);
        let sf = f64::from(surf);
        let (oh, ol) = dd_mul::<HW_FMA>(rh, rl, sf, 0.0);
        // Error bound propagated from x87 dot + square + sub + sqrt + mul
        let err = ((proj_h.abs() * proj_abs + rad_h) / rh + oh.abs())
            * sf.abs().max(1.0)
            * 2.0_f64.powi(-60);
        Some((oh, ol, err))
    }

    #[inline(always)]
    fn zero_surf_ok(normal: V, axis: [f32; 3]) -> bool {
        if axis == [0.; 3] {
            return true;
        }
        let p = (normal[2] * f64::from(axis[2]) + normal[1] * f64::from(axis[1]))
            + normal[0] * f64::from(axis[0]);
        p.abs() < 1.0004
    }

    if !normal.iter().all(|v| v.is_finite() && v.abs() <= 16.0) {
        return None;
    }
    let sa_zero = sa.2.to_bits() == 0;
    let sb_zero = sb.2.to_bits() == 0;
    // Fast 1-dot path for centered sphere / non-rotating body against a fixed/stationary surface.
    if sa_zero
        && sb_zero
        && b_vel.iter().all(|x| x.to_bits() == 0)
        && zero_surf_ok(normal, sa.3)
        && zero_surf_ok(normal, sb.3)
    {
        let (vah, val, va_abs) = dd_dot::<HW_FMA>(normal, a_vel)?;
        if vah == 0. && val == 0. && va_abs == 0. {
            return Some(0.);
        }
        return certify_double_sum(-vah, -val, va_abs * 2.0_f64.powi(-61));
    }
    let (vah, val, va_abs) = dd_dot::<HW_FMA>(normal, a_vel)?;
    let (vbh, vbl, vb_abs) = dd_dot::<HW_FMA>(normal, b_vel)?;
    let (rah, ral, ra_err) = if sa.2 == 0. {
        if !zero_surf_ok(normal, sa.3) {
            return None;
        }
        (f64::from(sa.2), 0., 0.)
    } else {
        let (aah, aal, aa_abs) = dd_dot::<HW_FMA>(normal, sa.3)?;
        dd_rot::<HW_FMA>(aah, aal, aa_abs, sa.2)?
    };
    let (rbh, rbl, rb_err) = if sb.2 == 0. {
        if !zero_surf_ok(normal, sb.3) {
            return None;
        }
        (f64::from(sb.2), 0., 0.)
    } else {
        let (abh, abl, ab_abs) = dd_dot::<HW_FMA>(normal, sb.3)?;
        dd_rot::<HW_FMA>(abh, abl, ab_abs, sb.2)?
    };

    let (ch, cl) = dd_add(vbh, vbl, -vah, -val);
    let (rh, rl) = dd_add(rah, ral, rbh, rbl);
    let (th, tl) = dd_add(ch, cl, rh, rl);
    let unc = (va_abs + vb_abs + ch.abs() + rh.abs() + th.abs()) * 2.0_f64.powi(-61)
        + ra_err
        + rb_err;
    if th == 0. && tl == 0. && unc == 0. {
        return (th.to_bits() == 0).then_some(0.);
    }
    certify_double_sum(th, tl, unc)
}

pub(super) fn projected_speed(
    a: &Body,
    b: &Body,
    normal: V,
    sa: (f32, f32, f32, [f32; 3]),
    sb: (f32, f32, f32, [f32; 3]),
) -> f64 {
    if let Some(speed) = projected_speed_fast(a.velocity, b.velocity, normal, sa, sb) {
        return speed;
    }
    projected_speed_slow(a, b, normal, sa, sb)
}

#[cold]
#[inline(never)]
fn projected_speed_slow(
    a: &Body,
    b: &Body,
    normal: V,
    sa: (f32, f32, f32, [f32; 3]),
    sb: (f32, f32, f32, [f32; 3]),
) -> f64 {
    // 0x1001797e–0x100179fe multiplies the saved f32 plane and core
    // fields, then adds Z, Y, X at x87 precision. A pair of binary32
    // operands has an exact binary64 product, including subnormals.
    let single = normal.map(|axis| axis as f32);
    let [velocity_a, velocity_b, axis_a, axis_b] = if single.map(f64::from) == normal {
        let dot_or_zero = |v: [f32; 3]| {
            if v == [0.; 3] && single.iter().all(|x| x.is_finite()) {
                load(0.)
            } else {
                crate::numerics::dot_single(single, v)
            }
        };
        [
            dot_or_zero(a.velocity),
            dot_or_zero(b.velocity),
            if sa.2 == 0. && sa.3 == [0.; 3] {
                load(0.)
            } else {
                crate::numerics::dot_single(single, sa.3)
            },
            if sb.2 == 0. && sb.3 == [0.; 3] {
                load(0.)
            } else {
                crate::numerics::dot_single(single, sb.3)
            },
        ]
    } else {
        let sum = |[x, y, z]: [Extended; 3]| wide_add(wide_add(z, y), x);
        let vectors = [a.velocity, b.velocity, sa.3, sb.3];
        let normal = normal.map(load);
        vectors.map(|v| sum(std::array::from_fn(|i| mul(normal[i], load_single(v[i])))))
    };
    let center = wide_sub(velocity_b, velocity_a);
    let rotation = |projection: Extended, surface_speed: f32| {
        // The factor at 0x10017a00–0x10017a1e is positive and finite
        // for projections in [-1, 1]. Its product with zero keeps that zero's sign.
        if surface_speed == 0. && projection.abs() <= load(1.) {
            return load_single(surface_speed);
        }
        let factor = square_root(wide_sub(
            load_single(1.001_f32),
            mul(projection, projection),
        ));
        mul(factor, load_single(surface_speed))
    };
    store_double(wide_add(
        center,
        wide_add(rotation(axis_a, sa.2), rotation(axis_b, sb.2)),
    ))
}

fn face_sector(
    raster: &RasterPoses<'_>,
    point_side: usize,
    (topology, point_edge): (TopologyView<'_>, usize),
    length: f64,
    normal: V,
    start: f64,
    end: f64,
    max_omega: f64,
) -> Option<f64> {
    let point_body = raster.bodies[point_side];
    let face_body = raster.bodies[1 - point_side];
    let angular = wide_add(load(max_omega), load(1e-19));
    let max_gradient = spill_double(mul(angular, wide_sub(load(end), load(start))));
    let world_normal = compact_vector(face_body.object_pose(start).1, normal, false);
    let local_normal_f64 = compact_vector(point_body.object_pose(start).1, world_normal, true);
    let local_normal = local_normal_f64.map(load);
    let max_gradient_f64 = store_double(max_gradient);
    let length = length.min(super::COLLISION_DISTANCE);
    let inv_diameter = f64::from(0.5_f32 / face_body.radius() as f32);
    let margin = mul(load(-f64::from(0.01_f32 * 0.1_f32)), load(inv_diameter));
    let threshold = store_double(mul(margin, load(length)) / load(super::COLLISION_DISTANCE));

    // calc_next_event_PF begins at opposite(prev(P)) and ends at P
    // (0x1002b175–0x1002b1b9 and 0x1002b2cc–0x1002b2e7).
    let [point_f64, _] = topology.edge_vertices(point_edge);
    let point = point_f64.map(load);
    let mut first = None;
    for incident in topology.point_sector_edges(point_edge) {
        let [_, neighbor] = topology.edge_vertices(incident);
        let cached_inverse = topology.point_face_gradient_scale(incident);
        // Fast hardware f64 guard: skip Extended gradient when clearly >= max_gradient.
        if let Some(inv_wide) = cached_inverse {
            let d0 = neighbor[0] - point_f64[0];
            let d1 = neighbor[1] - point_f64[1];
            let d2 = neighbor[2] - point_f64[2];
            let p2 = local_normal_f64[2] * d2;
            let p1 = local_normal_f64[1] * d1;
            let p0 = local_normal_f64[0] * d0;
            let proj = (p2 + p1) + p0;
            let inv_f64 = store_double(inv_wide);
            let approx = proj * inv_f64;
            let err = ((p2.abs() + p1.abs() + p0.abs()) * inv_f64.abs() + max_gradient_f64.abs())
                * (32. * f64::EPSILON)
                + 1e-100;
            if approx.is_finite() && err.is_finite() && approx >= max_gradient_f64 + err {
                continue;
            }
        }
        let edge = std::array::from_fn(|axis| wide_sub(load(neighbor[axis]), point[axis]));
        let (initial, inverse) = point_face_gradient_with_scale(local_normal, edge, cached_inverse);
        if initial < max_gradient {
            let initial = store_double(initial);
            if initial <= threshold {
                return Some(start);
            }
            let direction = edge.map(|axis| store_double(mul(spill_double(axis), inverse)));
            let sample = |time, index| {
                let poses = raster.at(time, index);
                let n = compact_vector(poses[1 - point_side].1, normal, false).map(load);
                let d = compact_vector(poses[point_side].1, direction, false).map(load);
                let [x, y, z] = std::array::from_fn(|axis| mul(n[axis], d[axis]));
                wide_add(wide_add(z, y), x)
            };
            if let Some(time) = super::ccd::raster_event_sampled(
                start,
                first.unwrap_or(end),
                threshold,
                angular,
                load(initial),
                &sample,
            ) {
                first = Some(time);
            }
        }
    }
    first
}

fn point_face_gradient_with_scale(
    normal: [Extended; 3],
    [x, y, z]: [Extended; 3],
    cached_inverse: Option<Extended>,
) -> (Extended, Extended) {
    // 0x1002b1e4–0x1002b245 uses the register values of X and Z
    // and reloads Y for both the projection and the f32 squared length.
    let edge = [x, spill_double(y), z];
    let [x, y, z] = std::array::from_fn(|axis| mul(normal[axis], edge[axis]));
    let projection = spill_double(wide_add(wide_add(z, y), x));
    let inverse = cached_inverse.unwrap_or_else(|| {
        let [x, y, z] = edge.map(|axis| mul(axis, axis));
        let square = store_single(wide_add(wide_add(x, y), z));
        super::ccd::inverse_sqrt(load(f64::from(square)), 3)
    });
    (mul(projection, inverse), inverse)
}

#[cfg(test)]
fn point_face_gradient(normal: [Extended; 3], edge: [Extended; 3]) -> (Extended, Extended) {
    point_face_gradient_with_scale(normal, edge, None)
}

#[cfg(test)]
#[test]
fn point_face_event_keeps_x_and_z_wide_only_for_the_initial_gradient() {
    // The original PF loop at 0x1002b1e4–0x1002b2b8 projects the
    // difference before writing the normalized edge into the solver.
    let tiny = 2.0_f64.powi(-54);
    let normalized = 0x3fe6_a09e_667f_3bcc;
    let negative_gradient = 0xbc86_a09e_667f_3bcc;
    for (point, neighbor, normal, gradient, direction) in [
        (
            [tiny, 0., 0.],
            [1., 1., 0.],
            [1., -1., 0.],
            negative_gradient,
            [normalized, normalized, 0],
        ),
        (
            [0., tiny, 0.],
            [1., 1., 0.],
            [-1., 1., 0.],
            0,
            [normalized, normalized, 0],
        ),
        (
            [0., 0., tiny],
            [0., 1., 1.],
            [0., -1., 1.],
            negative_gradient,
            [0, normalized, normalized],
        ),
    ] {
        let edge = std::array::from_fn(|axis| wide_sub(load(neighbor[axis]), load(point[axis])));
        let (value, inverse) = point_face_gradient(normal.map(load), edge);
        assert_eq!(store_double(value).to_bits(), gradient);
        assert_eq!(
            edge.map(|axis| store_double(mul(spill_double(axis), inverse)).to_bits()),
            direction
        );
    }
}
fn point_pair_sector(
    raster: &RasterPoses<'_>,
    topologies: [(TopologyView<'_>, usize); 2],
    points: [V; 2],
    features: Closest,
    [start, end]: [f64; 2],
    start_poses: PosePair,
    worst_speed: f64,
    speeds: [CollisionSpeeds; 2],
) -> Option<f64> {
    let max_gap = spill_double(wide_add(
        mul(sub_double(end, start), load(worst_speed)),
        load_single(features.distance as f32),
    ));
    let radius = raster.bodies[0].radius().max(raster.bodies[1].radius());
    // 0x1002bf76–0x1002c00e compares the wide maximum gap squared,
    // then reloads its f64 copy if it wins the comparison.
    let max_square = mul(max_gap, max_gap);
    let threshold = load(super::COLLISION_DISTANCE);
    let collision_square = mul(threshold, threshold);
    let square = if max_square < collision_square || max_square.is_nan() {
        spill_double(max_square)
    } else {
        collision_square
    };
    let safe = spill_double(mul(square, load(-0.5)) / load(radius));
    let [first_side, second_side] = [features.first, 1 - features.first];
    let [first_speed, second_speed] = [first_side, second_side].map(|side| {
        // IVP_U_Float_Point::fast_real_length (0x1000e480).
        let [x, y, z] = points[side].map(|axis| mul(load(axis), load(axis)));
        let length = square_root(wide_add(wide_add(x, y), z));
        wide_add(
            mul(length, load_single(speeds[side].1)),
            load_single(speeds[side].0),
        )
    });
    let first_speed = spill_double(first_speed);
    // The matrix caches start from the same pose pair for all adjacent
    // edges. Their two stored world points are independent of the edge.
    let world_points = std::array::from_fn(|i| {
        let (origin, basis) = start_poses[i];
        compact_vertex_world(origin, basis, points[i])
    });
    let mut first = None;
    for side in [first_side, second_side] {
        let (topology, edge) = topologies[1 - side];
        // Only the first point's speed is spilled before the two additions
        // in the deviation calculation (0x1002bf09–0x1002bf6d).
        let rotation = mul(max_gap, load_single(speeds[1 - side].1));
        let max_speed = spill_double(wide_add(wide_add(rotation, second_speed), first_speed));
        // The DLL starts at point->prev->opposite and follows that same
        // step until it visits the original edge (0x1002c0ad–0x1002c0c9,
        // 0x1002c1f2–0x1002c21a).
        for incident in topology.point_sector_edges(edge) {
            let sector = topology.point_pair_sector_edge(incident);
            // The inverse multiplies the f64 square before the safety
            // margin is applied (0x1002c1be–0x1002c1df).
            let threshold = store_double(mul(mul(sector.inverse, load(sector.square)), safe));
            let sample = |poses| {
                point_pair_sector_value(
                    in_feature_order(poses, side),
                    points[side],
                    points[1 - side],
                    sector.axis,
                )
            };
            // find_first_t_for_value_max_dev compares the stored f64 sample
            // and can return the base time immediately (0x10037948–0x10037968).
            let initial = spill_double(point_pair_sector_projection(
                in_feature_order(world_points, side),
                start_poses[1 - side].1,
                sector.axis,
            ));
            let candidate = if initial <= load(threshold) || initial.is_nan() || threshold.is_nan()
            {
                Some(start)
            } else {
                super::ccd::raster_event_sampled(
                    start,
                    first.unwrap_or(end),
                    threshold,
                    max_speed,
                    initial,
                    &|time, index| sample(raster.at(time, index)),
                )
            };
            if let Some(time) = candidate {
                first = Some(time);
            }
        }
    }
    first
}

fn point_pair_sector_value(
    [(pa, ra), (pb, rb)]: PosePair,
    point: V,
    edge: V,
    direction: V,
) -> Extended {
    // IVP_3D_Solver_S_VALS::get_value (0x1002abc0) uses two stored world
    // points and a stored world direction. The following differences and
    // dot product stay in x87 (0x1002abfd–0x1002ac29).
    let point = compact_vertex_world(pa, ra, point);
    let edge = compact_vertex_world(pb, rb, edge);
    point_pair_sector_projection([point, edge], rb, direction)
}

fn point_pair_sector_projection([point, edge]: [V; 2], basis: M, direction: V) -> Extended {
    let direction = compact_vector(basis, direction, false);
    let [x, y, z] = std::array::from_fn(|i| mul(sub_double(edge[i], point[i]), load(direction[i])));
    wide_add(wide_add(z, y), x)
}

#[cfg(test)]
#[test]
fn point_pair_sector_keeps_the_retail_displacement_in_x87() {
    let tiny = 2.0_f64.powi(-54);
    let poses = [([0.; 3], rotation([0., 0., 0., 1.])); 2];
    let sample = point_pair_sector_value(poses, [0., tiny, 0.], [1., 1., 0.], [-1., 1., 0.]);
    assert_eq!(store_double(sample).to_bits(), (-tiny).to_bits());
}

fn incident_vertices(point: V, faces: &[Triangle]) -> Vec<V> {
    let mut neighbors = Vec::new();
    for face in faces.iter().filter(|f| f.vertices.contains(&point)) {
        for &vertex in &face.vertices {
            if vertex != point && !neighbors.contains(&vertex) {
                neighbors.push(vertex);
            }
        }
    }
    neighbors
}

fn point_edge_sector(
    ctx: QueryContext<'_>,
    a: &Body,
    faces_a: &[Triangle],
    b: &Body,
    faces_b: &[Triangle],
    features: &Closest,
    end: f64,
    worst_speed: f64,
) -> Option<f64> {
    let (point_body, point_faces, point, edge_body, edge_faces, edge) =
        match (features.a, features.b) {
            (Feature::Point(point), Feature::Edge(edge)) => (a, faces_a, point, b, faces_b, edge),
            (Feature::Edge(edge), Feature::Point(point)) => (b, faces_b, point, a, faces_a, edge),
            _ => return None,
        };
    let start = ctx.time_seconds;
    let poses = |time, cached| {
        if cached {
            (point_body.object_pose(time), edge_body.object_pose(time))
        } else {
            (point_body.pose_at(time), edge_body.pose_at(time))
        }
    };
    let mut best = end;
    let mut found = false;
    let mut search = |threshold, speed, sample: &dyn Fn(f64, bool) -> f64| {
        let initial = sample(start, true);
        let time = if initial <= threshold {
            Some(start)
        } else {
            super::ccd::raster_event(start, best, threshold, speed, initial, |t| sample(t, false))
        };
        if let Some(time) = time {
            best = time;
            found = true;
        }
    };
    let direction = sub(edge[1], edge[0]);
    // PK -> PF: test the inward boundary of each face incident to the edge.
    for face in edge_faces
        .iter()
        .filter(|f| edge.iter().all(|p| f.vertices.contains(p)))
    {
        let Some(&third) = face.vertices.iter().find(|p| !edge.contains(p)) else {
            continue;
        };
        let outward = unit(cross(direction, cross(direction, sub(third, edge[0]))));
        search(
            -f64::from(0.01_f32 * 0.1_f32),
            worst_speed,
            &|time, cached| {
                let ((p, pr), (k, kr)) = poses(time, cached);
                let delta = sub(add(p, transform(pr, point)), add(k, transform(kr, edge[0])));
                dot(delta, transform(kr, outward))
            },
        );
    }
    let point_speed = point_body.collision_speeds();
    let edge_speed = edge_body.collision_speeds();
    let separation = f64::from(features.distance as f32);
    let min_separation = (separation - worst_speed * (best - start)).max(1e-8);
    let angular_speed = f64::from(point_speed.1) + f64::from(edge_speed.1);
    let max_speed = (length(point) * f64::from(point_speed.1)
        + f64::from(point_speed.0)
        + f64::from(edge_speed.0)
        + f64::from(edge_speed.2))
        / min_separation
        + angular_speed;
    let threshold = -f64::from(0.3_f32)
        * separation.min(super::COLLISION_DISTANCE)
        * f64::from(0.5_f32 / edge_body.radius() as f32)
        * 2.;
    let edge_axis = unit(direction);
    // PK -> KK: project the point onto the edge and test its neighbors
    // against that perpendicular. The angular sector advances before impact.
    for neighbor in incident_vertices(point, point_faces) {
        let axis = unit(sub(neighbor, point));
        let sample = |time, cached| {
            let ((p, pr), (k, kr)) = poses(time, cached);
            let delta = sub(add(p, transform(pr, point)), add(k, transform(kr, edge[0])));
            let edge_axis = transform(kr, edge_axis);
            let normal = unit(cross(cross(edge_axis, delta), edge_axis));
            dot(transform(pr, axis), normal)
        };
        let initial = sample(start, true);
        let time = if initial <= threshold {
            Some(start)
        } else {
            super::ccd::raster_event(start, best, threshold, max_speed, initial, |t| {
                sample(t, false)
            })
        };
        if let Some(time) = time {
            best = time;
            found = true;
        }
    }
    found.then_some(best)
}

fn edge_sector(
    raster: &RasterPoses<'_>,
    topologies: [(TopologyView<'_>, usize); 2],
    first: usize,
    pair: &EdgePairPrediction,
    start_poses: PosePair,
    start: f64,
    end: f64,
    angular: f64,
) -> Option<f64> {
    if angular <= 0. {
        return None;
    }
    let [k, l] = in_feature_order(raster.bodies, first);
    let [kn, ln] = in_feature_order(topologies, first)
        .map(|(topology, edge)| topology.edge_face_normals(edge));
    let [kv, lv] = pair.directions;
    let start_poses = in_feature_order(start_poses, first);
    let mut best = end;
    let mut found = false;
    let mut search = |threshold: f64,
                      speed: Extended,
                      initial: Extended,
                      sample: &dyn Fn(PosePair) -> Extended| {
        let result = if initial <= load(threshold) {
            Some(start)
        } else {
            super::ccd::raster_event_sampled(
                start,
                best,
                threshold,
                speed,
                initial,
                &|time, index| sample(in_feature_order(raster.at(time, index), first)),
            )
        };
        if let Some(time) = result.filter(|&time| time <= best) {
            best = time;
            found = true;
        }
    };

    let square = |normal: V| {
        let [x, y, z] = normal.map(load);
        wide_add(wide_add(mul(y, y), mul(z, z)), mul(x, x))
    };
    // KK_PARALLEL evaluates the same starting cross product used to
    // choose the collision side (0x1002b620; calc_next_event_KK).
    search(
        1e-19,
        wide_add(load(angular * 2.), load(1e-19)),
        square(pair.start_normal),
        &|poses| square(EdgePairPrediction::world_normal(pair.directions, poses)),
    );

    let angular = wide_add(load(angular), load(1e-19));
    let limits = [k, l]
        .map(|body| -f64::from(0.01_f32 * 0.1_f32) * f64::from(0.5_f32 / body.radius() as f32));
    for (i, normal) in kn.into_iter().chain(ln).enumerate() {
        let edge_side = usize::from(i < 2);
        let mut direction = [kv, lv][edge_side];
        if pair.side ^ (i & 1) == 0 {
            direction = direction.map(|axis| -axis);
        }
        let sample = |poses: PosePair| {
            let edge = compact_vector(poses[edge_side].1, direction, false).map(load);
            let normal = compact_vector(poses[1 - edge_side].1, normal, false).map(load);
            let [x, y, z] = std::array::from_fn(|axis| mul(edge[axis], normal[axis]));
            wide_add(wide_add(z, y), x)
        };
        search(limits[edge_side], angular, sample(start_poses), &sample);
    }
    found.then_some(best)
}
