//! Persistent closest features are also the coordinate frames of friction.
//! Querying the same face afresh at impact loses the edge that led into it.
use super::{FastMap, PhysicsWorld, Shape, collision::Triangle, math::*};
use std::sync::Arc;

/// Copy-on-write map of tracked sphere-triangle features with single-lookup
/// mutation when unshared and direct `make_mut()` hoisting across batch updates.
#[derive(Default)]
pub(super) struct TrackedMap(Arc<FastMap<u32, Tracked>>);

impl Clone for TrackedMap {
    #[inline]
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl TrackedMap {
    #[inline]
    pub(super) fn contains_key(&self, key: &u32) -> bool {
        self.0.contains_key(key)
    }

    #[inline]
    pub(super) fn get(&self, key: &u32) -> Option<&Tracked> {
        self.0.get(key)
    }

    #[inline]
    pub(super) fn get_mut(&mut self, key: &u32) -> Option<&mut Tracked> {
        if Arc::strong_count(&self.0) > 1 && !self.0.contains_key(key) {
            return None;
        }
        Arc::make_mut(&mut self.0).get_mut(key)
    }

    #[inline]
    pub(super) fn make_mut(&mut self) -> &mut FastMap<u32, Tracked> {
        Arc::make_mut(&mut self.0)
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn insert(&mut self, key: u32, value: Tracked) -> Option<Tracked> {
        Arc::make_mut(&mut self.0).insert(key, value)
    }

    #[inline]
    pub(super) fn values_mut(&mut self) -> std::collections::hash_map::ValuesMut<'_, u32, Tracked> {
        Arc::make_mut(&mut self.0).values_mut()
    }

    #[inline]
    fn restore_from(&mut self, src: &Self) {
        if Arc::ptr_eq(&self.0, &src.0) {
            return;
        }
        if src.0.len() <= 16
            && let Some(dst) = Arc::get_mut(&mut self.0)
        {
            dst.clone_from(&src.0);
        } else {
            self.0 = Arc::clone(&src.0);
        }
    }
}

impl std::ops::Index<&u32> for TrackedMap {
    type Output = Tracked;

    #[inline]
    fn index(&self, key: &u32) -> &Self::Output {
        self.get(key).expect("missing TrackedMap entry")
    }
}
/// Per-pair cache of `queries.exact` indices that can still produce a
/// transition or collision event within the current PSI. Triangles whose
/// cached roots and face-sector are provably empty are skipped on subsequent
/// `exact_sphere_mesh_sweep` calls until the pair or PSI changes.
#[derive(Clone, Default)]
pub(super) struct SweepActiveCache {
    pub(super) stamp: (u64, u64, u64, u64, u64),
    pub(super) active_indices: Vec<usize>,
    pub(super) valid: bool,
}

impl SweepActiveCache {
    #[inline]
    pub(super) fn invalidate(&mut self) {
        self.valid = false;
    }
}

#[derive(Default)]
struct HullFeatureMap(Option<Arc<FastMap<u32, Feature>>>);

impl Clone for HullFeatureMap {
    #[inline]
    fn clone(&self) -> Self {
        Self(self.0.as_ref().map(Arc::clone))
    }
}

impl HullFeatureMap {
    #[inline]
    fn len(&self) -> usize {
        self.0.as_ref().map_or(0, |m| m.len())
    }

    #[inline]
    fn get(&self, key: &u32) -> Option<Feature> {
        self.0.as_ref()?.get(key).copied()
    }

    #[inline]
    fn insert(&mut self, key: u32, value: Feature) {
        Arc::make_mut(self.0.get_or_insert_with(Arc::default)).insert(key, value);
    }

    #[inline]
    fn remove_if_present(&mut self, key: &u32) {
        if let Some(map) = &mut self.0
            && map.contains_key(key)
        {
            Arc::make_mut(map).remove(key);
        }
    }

    fn retain(&mut self, f: impl FnMut(&u32, &mut Feature) -> bool) {
        if let Some(map) = &mut self.0 {
            Arc::make_mut(map).retain(f);
        }
    }

    #[inline]
    fn restore_from(&mut self, src: &Self) {
        match (&mut self.0, &src.0) {
            (None, None) => {}
            (Some(d), Some(s)) if Arc::ptr_eq(d, s) => {}
            (Some(d), Some(s)) => {
                if s.len() <= 16
                    && let Some(dst) = Arc::get_mut(d)
                {
                    dst.clone_from(s);
                } else {
                    *d = Arc::clone(s);
                }
            }
            _ => self.0 = src.0.clone(),
        }
    }
}

#[derive(Default)]
pub(super) struct Queries {
    stamp: Option<super::polyhedron::PairStamp>,
    lifecycle: super::mindist::Lifecycle,
    revival: Option<f64>,
    /// Compact feature-sorted exact triangles (replaces per-pair `BTreeMap`).
    pub(super) exact: Vec<(u32, u64, Triangle)>,
    pub(super) tracked: TrackedMap,
    /// Lightweight 8B-per-entry feature store for far hull triangles so they
    /// never bloat the 256B-per-entry `tracked` map until approaching contact.
    hull_features: HullFeatureMap,
    pub(super) sweep_cache: SweepActiveCache,
    exact_scratch: Vec<(Triangle, u64)>,
    serial_scratch: Vec<(u32, u64)>,
    convex_lifecycle: super::mindist::Lifecycle<()>,
    convex_handles: Option<[super::poly_query::Handle; 2]>,
    convex_event_base: f64,
    convex_recheck: bool,
    // Direct insertion of a terminal mindist between PSI updates has no
    // retry delay (0x100165e1 -> 0x1001705a -> 0x10017b71).
    convex_inserted: bool,
    // A sector crossing can change the triangle that owns the closest edge.
    // The short retry belongs to the convex ledge, not to the old triangle.
    pub(super) convex_sector_time: Option<f64>,
    pub dirty: Vec<u32>,
}

impl Queries {
    pub(super) fn restore_from(&mut self, src: &Self) {
        if self.stamp != src.stamp {
            self.stamp.clone_from(&src.stamp);
        }
        self.lifecycle.restore_from(&src.lifecycle);
        self.revival = src.revival;
        if !self.exact.is_empty() || !src.exact.is_empty() {
            self.exact.clone_from(&src.exact);
        }
        self.tracked.restore_from(&src.tracked);
        self.hull_features.restore_from(&src.hull_features);
        self.sweep_cache.invalidate();
        self.convex_lifecycle.restore_from(&src.convex_lifecycle);
        self.convex_handles = src.convex_handles;
        self.convex_event_base = src.convex_event_base;
        self.convex_recheck = src.convex_recheck;
        self.convex_inserted = src.convex_inserted;
        self.convex_sector_time = src.convex_sector_time;
        if !self.dirty.is_empty() || !src.dirty.is_empty() {
            self.dirty.clone_from(&src.dirty);
        }
    }

    pub(super) fn rebase_clock(&mut self, old_time: f64) {
        self.stamp = None;
        self.revival = self.revival.map(|t| (t - old_time).min(0.));
        self.lifecycle.rebase_clock(old_time);
        self.convex_lifecycle.rebase_clock(old_time);
        self.convex_event_base = (self.convex_event_base - old_time).min(0.);
        self.convex_sector_time = self.convex_sector_time.map(|t| (t - old_time).min(0.));
        self.sweep_cache.invalidate();
        for tracked in self.tracked.values_mut() {
            tracked.invalidate_predictions();
            tracked.event_base = (tracked.event_base - old_time).min(0.);
            tracked.last_collision = tracked.last_collision.map(|t| (t - old_time).min(0.));
        }
    }
}

impl Clone for Queries {
    fn clone(&self) -> Self {
        Self {
            stamp: self.stamp.clone(),
            lifecycle: self.lifecycle.clone(),
            revival: self.revival,
            exact: self.exact.clone(),
            tracked: self.tracked.clone(),
            hull_features: self.hull_features.clone(),
            sweep_cache: SweepActiveCache::default(),
            exact_scratch: Vec::new(),
            serial_scratch: Vec::new(),
            convex_lifecycle: self.convex_lifecycle.clone(),
            convex_handles: self.convex_handles,
            convex_event_base: self.convex_event_base,
            convex_recheck: self.convex_recheck,
            convex_inserted: self.convex_inserted,
            convex_sector_time: self.convex_sector_time,
            dirty: self.dirty.clone(),
        }
    }
}
#[derive(Clone, Debug)]
pub(super) struct Tracked {
    pub feature: Feature,
    pub serial: u64,
    pub event_base: f64,
    pub sector_serial: u64,
    pub last_collision: Option<f64>,
    pub collision_roots: Option<super::ccd::CollisionRoots>,
    // One absolute prediction for the retained vertex or face.
    pub static_root: Option<Option<f64>>,
    pub face_sector: Option<Option<super::ccd::FaceSector>>,
    pub geometry: Option<Arc<super::ccd::StaticTriangleGeometry>>,
}
impl Tracked {
    // A bulk update visits the most recently admitted mindist first.
    // Equal-time inserts go to the front, so the oldest serial wins.
    // A sector callback requeues just one mindist (0x1001821a). If
    // callbacks share a timestamp, the last one requeued wins the tie.
    pub(super) fn queue_priority(&self) -> u64 {
        if self.sector_serial == 0 {
            self.serial
        } else {
            !self.sector_serial
        }
    }


    pub(super) fn invalidate_predictions(&mut self) {
        self.collision_roots = None;
        self.static_root = None;
        self.face_sector = None;
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Feature {
    Vertex(usize),
    Edge(usize),
    Face(usize),
}
// At a vertex the incoming edge wins ties and supplies the friction basis.
// The engine stores the squared length as a float before the reciprocal
// square root (0x10032247..0x1003227C). Rounding the final projection
// instead can reverse nearly symmetric walks.
#[inline]
fn prefer_incoming(a: V, b: V, c: V, offset: V, p0: f64, p1: f64) -> bool {
    let g0 = p0 / length(sub(b, a));
    let g1 = p1 / length(sub(c, a));
    if (g0 - g1).abs() > f64::from(f32::EPSILON) * g0.max(g1) {
        return g1 > g0;
    }
    vertex_projection_tie(a, b, c, offset)
}

#[cold]
fn vertex_projection_tie(a: V, b: V, c: V, offset: V) -> bool {
    use crate::numerics::{add, load, load_single, mul, store_double, store_single, sub};
    let terms = |p: V| std::array::from_fn::<_, 3, _>(|i| mul(load(p[i]), load(offset[i])));
    let [x, y, z] = terms(a);
    let origin = load(store_double(add(add(x, y), z)));
    let project = |end: V| {
        let [x, y, z] = terms(end);
        let dot = load(store_double(sub(add(add(z, x), y), origin)));
        let [x, y, z] = std::array::from_fn::<_, 3, _>(|i| {
            let delta = sub(load(end[i]), load(a[i]));
            mul(delta, delta)
        });
        let square = store_single(add(add(z, y), x));
        mul(dot, super::ccd::inverse_sqrt(load_single(square), 3))
    };
    // Compare both scores at the same precision so identical projections
    // preserve the incoming edge, even for irrational reciprocal lengths.
    project(b) <= project(c)
}

impl Feature {
    pub fn edge(self) -> usize {
        match self {
            Self::Vertex(i) | Self::Edge(i) | Self::Face(i) => i,
        }
    }
    /// Directed half-edge: 0..3 follow the authored triangle; 3..6 are its
    /// opposite face. A closest geometric edge alone loses the walk direction.
    pub fn edge_vertices(self) -> (usize, usize) {
        let code = self.edge();
        let start = code % 3;
        (start, (start + if code < 3 { 1 } else { 2 }) % 3)
    }
    pub(super) fn directed(start: usize, end: usize) -> usize {
        start + if end == (start + 1) % 3 { 0 } else { 3 }
    }
    pub fn with_edge_direction(self, triangle: &Triangle, endpoints: [V; 2]) -> Option<Self> {
        let Self::Edge(_) = self else {
            return None;
        };
        let (a, b) = self.edge_vertices();
        if endpoints == [triangle.vertices[a], triangle.vertices[b]] {
            Some(self)
        } else if endpoints == [triangle.vertices[b], triangle.vertices[a]] {
            Some(Self::Edge(Self::directed(b, a)))
        } else {
            None
        }
    }
    fn next(code: usize) -> usize {
        if code < 3 {
            (code + 1) % 3
        } else {
            (code + 2) % 3 + 3
        }
    }
    fn opposite(code: usize) -> usize {
        let (a, b) = Self::Edge(code).edge_vertices();
        Self::directed(b, a)
    }
    pub fn advance(self, triangle: &Triangle, point: V) -> Self {
        self.advance_with_closest_feature(triangle, point, || triangle.closest_feature(point).1)
    }

    fn advance_with_closest_feature(
        self,
        triangle: &Triangle,
        point: V,
        closest_feature: impl Fn() -> Feature,
    ) -> Self {
        let vertices = triangle.vertices;
        let mut feature = self;
        let mut closest = None;
        // BP -> BK -> BF is a walk, even when the final closest feature is
        // another edge. Passing through BF can change the half-edge winding.
        for _ in 0..32 {
            let code = feature.edge();
            feature = match feature {
                Self::Vertex(_) => {
                    let (a, _) = feature.edge_vertices();
                    let offset = sub(point, vertices[a]);
                    let direction = if code < 3 { 1 } else { 2 };
                    let c0 = (a + direction) % 3;
                    let c1 = (a + 3 - direction) % 3;
                    let v0 = sub(vertices[c0], vertices[a]);
                    let v1 = sub(vertices[c1], vertices[a]);
                    let p0 = dot(offset, v0);
                    let p1 = dot(offset, v1);
                    let next = if p0 > 0. && p1 > 0. {
                        if prefer_incoming(vertices[a], vertices[c0], vertices[c1], offset, p0, p1)
                        {
                            c1
                        } else {
                            c0
                        }
                    } else if p0 > 0. {
                        c0
                    } else if p1 > 0. {
                        c1
                    } else {
                        return feature;
                    };
                    Self::Edge(Self::directed(next, a))
                }
                Self::Edge(_) => {
                    let (a, b) = feature.edge_vertices();
                    let edge = sub(vertices[b], vertices[a]);
                    let offset = sub(point, vertices[a]);
                    let projection = dot(offset, edge);
                    if projection < 0. {
                        Self::Vertex(code)
                    } else if projection > dot(edge, edge) {
                        Self::Vertex(Self::next(code))
                    } else {
                        let other = sub(vertices[3 - a - b], vertices[a]);
                        let normal = cross(edge, other);
                        if dot(cross(edge, offset), normal) <= 0. {
                            return feature;
                        }
                        // A terminal triangle has two faces. When both permit
                        // a plane step, the visible face takes precedence.
                        Self::Face(if dot(offset, normal) < 0. {
                            Self::opposite(code)
                        } else {
                            code
                        })
                    }
                }
                Self::Face(_) => {
                    if matches!(*closest.get_or_insert_with(&closest_feature), Self::Face(_)) {
                        return feature;
                    }
                    let mut candidate = code;
                    let mut nearest = code;
                    let mut distance = f64::INFINITY;
                    for _ in 0..3 {
                        let (a, b) = Self::Edge(candidate).edge_vertices();
                        let v = sub(vertices[b], vertices[a]);
                        let s = (dot(sub(point, vertices[a]), v) / dot(v, v)).clamp(0., 1.);
                        let delta = sub(point, add(vertices[a], scale(v, s)));
                        let d = dot(delta, delta);
                        if d < distance {
                            distance = d;
                            nearest = candidate;
                        }
                        candidate = Self::next(candidate);
                    }
                    Self::Edge(nearest)
                }
            };
        }
        feature
    }
}
#[inline(always)]
fn feature_stationary(current: Feature, nearest: Feature) -> bool {
    match (current, nearest) {
        (Feature::Face(_), Feature::Face(_)) => true,
        (Feature::Vertex(c), Feature::Vertex(v)) => c % 3 == v,
        _ => false,
    }
}

#[inline(always)]
fn sphere_triangle_distance(
    radial: V,
    sq: f64,
    radius: f64,
    is_new: bool,
    tracing: bool,
    limit: f64,
) -> (f64, V) {
    if !tracing
        && let Some((gap, normal)) =
            super::ccd::rounded_edge_projection(sq, 1., radial.map(|v| -v), radius)
        && (!is_new || f64::from(gap.next_down()) > limit || f64::from(gap.next_up()) <= limit)
    {
        return (f64::from(gap), normal);
    }
    sphere_triangle_distance_slow(radial, radius)
}

#[cold]
#[inline(never)]
fn sphere_triangle_distance_slow(radial: V, radius: f64) -> (f64, V) {
    use crate::numerics::{load, square_root, store_double};
    let delta = radial.map(load);
    let square = ((delta[0] * delta[0]) + (delta[1] * delta[1])) + (delta[2] * delta[2]);
    (
        store_double(square_root(square) - load(radius)),
        super::ccd::normalized_single(radial, square, 4).map(f64::from),
    )
}

#[cold]
#[inline(never)]
fn trace_sphere_query(
    now: f64,
    mesh_id: u32,
    triangle: &Triangle,
    previous_feature: Feature,
    next_feature: Feature,
    center: V,
    distance: f64,
) {
    eprintln!(
        "SPHERE_QUERY time={now} mesh={mesh_id} feature={} previous={previous_feature:?} next={next_feature:?} center={center:?} distance={distance} vertices={:?}",
        triangle.feature, triangle.vertices
    );
}

impl PhysicsWorld {
    pub(super) fn tracked_proximity(
        &self,
        sphere: u32,
        mesh: u32,
        feature: u32,
    ) -> Option<&Tracked> {
        self.sphere_queries
            .get(&(sphere, mesh))?
            .tracked
            .get(&feature)
    }

    // After the final propagated push IVP removes the triggering
    // mindist (0x1002441c). Static triangles, like convex surface
    // queries, must wait for a parent rescan before firing again.
    #[cold]
    pub(super) fn discard_saturated_triangle(&mut self, key: super::ContactKey) {
        let Ok(feature) = u32::try_from(key.feature) else {
            return;
        };
        for pair in [(key.a, key.b), (key.b, key.a)] {
            if let Some(q) = self.sphere_queries.get_mut(&pair)
                && self.bodies[&pair.1].fixed
                && q.lifecycle.is_exact(feature)
            {
                q.lifecycle.remove_surface_query(feature);
                q.exact.retain(|&(f, _, _)| f != feature);
                q.tracked.make_mut().remove(&feature);
                q.hull_features.remove_if_present(&feature);
                q.dirty.retain(|&f| f != feature);
                q.sweep_cache.invalidate();
                self.exhausted_impacts.pop();
                self.event_queue.mark_dirty(pair.0, pair.1);
                return;
            }
        }
    }

    pub(super) fn recheck_sphere_triangle(&mut self, key: super::ContactKey, sector: bool) {
        let Ok(feature) = u32::try_from(key.feature) else {
            return;
        };
        // simulate_time_event rechecks the delivered mindist (0x100181c4).
        // The event key orders the bodies by ID; the query puts the sphere first.
        for pair in [(key.a, key.b), (key.b, key.a)] {
            if self
                .sphere_queries
                .get(&pair)
                .is_some_and(|query| query.tracked.contains_key(&feature))
                && let Some(query) = self.sphere_queries.get_mut(&pair)
                && let Some(tracked) = query.tracked.get_mut(&feature)
            {
                tracked.invalidate_predictions();
                tracked.event_base = self.clock.time_seconds;
                tracked.sector_serial = if sector {
                self.proximity_serial += 1;
                self.proximity_serial
            } else {
                0
            };
                query.sweep_cache.invalidate();
                if !query.dirty.contains(&feature) {
                    query.dirty.push(feature);
                }
            }
        }
    }

    pub(super) fn inserted_sphere_hull(&self, sphere: u32, hull: u32, time: f64) -> bool {
        self.sphere_queries
            .get(&(sphere, hull))
            .is_some_and(|q| q.convex_inserted && q.convex_event_base == time)
    }

    pub(super) fn recheck_sphere_hull(&mut self, [sphere, hull]: [u32; 2], sector: bool) {
        if let Some(query) = self.sphere_queries.get_mut(&(sphere, hull)) {
            query.convex_recheck = true;
            query.convex_inserted = false;
            query.convex_sector_time = sector.then_some(self.clock.time_seconds);
        }
    }

    pub(super) fn rechecked_sphere_hull_impact(&self, key: super::ContactKey) -> super::ContactKey {
        let [a, b] = [&self.bodies[&key.a], &self.bodies[&key.b]];
        let (sphere, hull, mesh) = match (&a.shape, &b.shape) {
            (Shape::Sphere(_), Shape::Convex(mesh)) => (a, b, mesh),
            (Shape::Convex(mesh), Shape::Sphere(_)) => (b, a, mesh),
            _ => return key,
        };
        self.sphere_hull_feature(sphere, hull, mesh)
            .map_or(key, |(handle, _)| super::ContactKey {
                feature: (handle.edge / 3) as u64,
                ..key
            })
    }

    pub(super) fn rechecked_convex_face(&self, key: super::ContactKey) -> Option<u64> {
        let [a, b] = [&self.bodies[&key.a], &self.bodies[&key.b]];
        let (sphere, hull, mesh) = match (&a.shape, &b.shape) {
            (Shape::Sphere(_), Shape::Convex(mesh)) => (a, b, mesh),
            (Shape::Convex(mesh), Shape::Sphere(_)) => (b, a, mesh),
            _ => return None,
        };
        let query = self.sphere_queries.get(&(sphere.id, hull.id))?;
        let from_hull = query
            .convex_handles
            .is_some_and(|[_, p]| p.kind == 2 && (p.edge / 3) as u64 == key.feature);
        // Fixed convex bodies use the static sweep. Its face sector can
        // advance independently of the cached ledge handle. At delivery,
        // IVP rechecks the whole ledge before creating the impact point.
        let from_sweep = hull.fixed
            && query
                .tracked
                .get(&(key.feature as u32))
                .is_some_and(|p| matches!(p.feature, Feature::Face(_)));
        if !from_hull && !from_sweep {
            return None;
        }
        let (current, _) = self.sphere_hull_feature(sphere, hull, mesh)?;
        // A face event can arrive after the nearest feature walked through
        // that face to an edge on the neighboring triangle of the same hull.
        Some((current.edge / 3) as u64)
    }

    pub(super) fn sphere_hull_feature(
        &self,
        sphere: &super::Body,
        hull: &super::Body,
        mesh: &super::collision::CollisionMesh,
    ) -> Option<(super::poly_query::Handle, f64)> {
        let query = self.sphere_queries.get(&(sphere.id, hull.id))?;
        super::poly_query::point_convex(
            sphere,
            hull,
            mesh,
            query.convex_handles,
            self.clock.time_seconds,
        )
        .map(|(_, handles)| (handles[1], query.convex_event_base))
    }

    pub(super) fn sphere_hull_is_exact(&self, sphere: u32, hull: u32) -> bool {
        self.sphere_queries
            .get(&(sphere, hull))
            .is_some_and(|query| query.convex_lifecycle.is_exact(0))
    }

    pub(super) fn tracked_sphere_hull(
        &self,
        sphere: u32,
        hull: u32,
    ) -> Option<(super::poly_query::Handle, f64)> {
        let query = self.sphere_queries.get(&(sphere, hull))?;
        Some((query.convex_handles?[1], query.convex_event_base))
    }

    pub(super) fn sphere_face_root(
        &self,
        sphere: u32,
        hull: u32,
        solve: impl FnOnce() -> Option<f64>,
    ) -> Option<f64> {
        // The timed event keeps its prediction until that mindist is
        // consumed or updated. Only affected cores update their exact
        // mindists after impact (IVP_Real_Object, 0x10009610).
        // Stored per-world rather than inside `Arc<Queries>` so immutable
        // checkpoints are never mutated across branches or threads.
        let key = (sphere, hull);
        if let Some(&cached) = self.convex_face_roots.lock().unwrap().get(&key) {
            return cached;
        }
        let solved = solve();
        *self
            .convex_face_roots
            .lock()
            .unwrap()
            .entry(key)
            .or_insert(solved)
    }

    pub(super) fn consume_sphere_face_root(&mut self, sphere: u32, hull: u32) {
        self.convex_face_roots
            .get_mut()
            .unwrap()
            .remove(&(sphere, hull));
    }

    pub(super) fn initialize_revived_convex_watchers(&mut self) {
        let ctx = super::QueryContext {
            time_seconds: self.clock.time_seconds,
            last_psi_seconds: self.clock.last_psi_seconds,
            psi: self.psi,
            next_psi_nominal: self.next_psi_nominal,
            gravity: self.gravity,
            broadphase: &self.broadphase,
        };
        let caches = &mut self.caches;
        let bodies = &self.bodies;
        let mut leaves = [Vec::new(), Vec::new()];
        for (a, b) in ctx.broadphase.pairs() {
            let (first, second) = (&bodies[&a], &bodies[&b]);
            if !matches!(first.shape, Shape::Compound(_))
                && !matches!(second.shape, Shape::Compound(_))
            {
                continue;
            }
            if !first.group.is_empty() && first.group == second.group {
                continue;
            }
            if caches.convex_compounds.contains_key(&(a, b)) {
                continue;
            }
            leaves[0].clear();
            leaves[1].clear();
            first.shape.leaves(&mut leaves[0]);
            second.shape.leaves(&mut leaves[1]);
            if leaves
                .iter()
                .flatten()
                .all(|shape| matches!(shape, Shape::Convex(_)))
            {
                // revive_cores_PSI -> get_all_near_mindists (0x10009a19)
                // constructs the watcher before calc_next_PSI_matrix
                // publishes the cores' new speeds. Its constructor
                // immediately scans both surfaces (0x100380ac).
                caches.convex_compounds.entry_or_default((a, b)).update(
                    ctx,
                    &mut caches.poly_queue,
                    &mut caches.poly_features,
                    &mut caches.invalid_convex,
                    first,
                    second,
                    [&leaves[0], &leaves[1]],
                );
            }
        }
    }

    pub(super) fn recheck_invalid_sphere(
        &mut self,
        pair: super::polyhedron::LedgePair,
        sphere: u32,
        hull: u32,
    ) -> crate::Result<()> {
        let point = &self.bodies[&sphere];
        let body = &self.bodies[&hull];
        let (Shape::Sphere(radius), Shape::Convex(mesh)) = (&point.shape, &body.shape) else {
            return Ok(());
        };
        let Some(query) = self.sphere_queries.get_mut(&(sphere, hull)) else {
            return Ok(());
        };
        let time = self.clock.time_seconds;
        match super::poly_query::point_convex_query(
            point,
            body,
            mesh,
            query.convex_handles,
            time,
            true,
        ) {
            Ok((mut closest, handles)) => {
                closest.distance -= *radius;
                closest.plane = Some(unit(sub(closest.points[0], closest.points[1])));
                query.convex_handles = Some(handles);
                query.convex_event_base = time;
                query.convex_inserted = false;
                query.convex_lifecycle.promote_invalid_terminal(closest);
                query.convex_recheck = true;
                self.caches.invalid_convex.remove(&pair);
                self.event_queue.mark_dirty(sphere, hull);
            }
            Err(super::poly_query::QueryFailure::Intrusion(handles)) => {
                query.convex_handles = handles.or(query.convex_handles);
                super::polyhedron::queue_movable_rescue(self, pair)?;
            }
            Err(super::poly_query::QueryFailure::Backside) => {}
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn refresh_proximities(&mut self, _dt: f64) {
        self.try_refresh_proximities().unwrap();
    }

    pub(super) fn try_refresh_proximities(&mut self) -> crate::Result<()> {
        self.refresh_with_revivals(&[])
    }

    pub(super) fn refresh_with_revivals(&mut self, waking: &[u32]) -> crate::Result<()> {
        // Count only listeners that cannot be retired by an earlier scan.
        // Both the overlap pass and stationary-sphere pass run ahead of
        // convex surface dispatch, so neither may bypass a full queue.
        fn blocked(
            phase: &super::broadphase::Broadphase,
            bodies: &super::BodyMap,
            queues: &super::polyhedron::PolyQueueMap,
            spheres: &super::CowFastMap<(u32, u32), Queries>,
            body: &super::Body,
            key: f32,
            delivered: &[(u32, f32)],
        ) -> bool {
            let Some(clock) = phase.clock_ref(body.id) else {
                return false;
            };
            let mut left = super::mindist::HULL_DISPATCH_LIMIT;
            if phase.overlap_dispatch(body.id).is_some_and(|k| k < key) {
                left -= 1;
            }
            for &(id, k) in delivered {
                if id == body.id && k <= key {
                    left -= 1;
                    if left == 0 {
                        return true;
                    }
                }
            }
            for id in phase.neighbors(body.id) {
                let other = &bodies[&id];
                if matches!(body.shape, Shape::Sphere(_)) {
                    if let Some(q) = spheres.get(&(body.id, id)) {
                        if other.fixed && matches!(other.shape, Shape::TriangleMesh(_)) {
                            left -= q.lifecycle.listeners_before(clock, key, left);
                        } else if (other.sleeping || other.fixed)
                            && matches!(other.shape, Shape::Convex(_))
                            && q.convex_lifecycle
                                .terminal_key(0, clock)
                                .is_some_and(|k| k < key)
                        {
                            left -= 1;
                        }
                    }
                } else if other.fixed && matches!(other.shape, Shape::TriangleMesh(_)) {
                    left -= queues.listeners_before(body, other, clock, key, left);
                } else if (other.fixed || other.sleeping)
                    && matches!(other.shape, Shape::Sphere(_))
                    && spheres.get(&(id, body.id))
                        .and_then(|q| q.convex_lifecycle.terminal_key(1, clock))
                        .is_some_and(|k| k < key)
                {
                    left -= 1;
                }
                if left == 0 {
                    return true;
                }
            }
            false
        }

        #[cfg(feature = "physics-profile")]
        let _span = super::profiling::span(super::profiling::Component::RefreshProximities);
        let refresh_stamp = |body: &mut super::Body| -> bool {
            if !body.collision_enabled
                || ((body.fixed || body.sleeping) && body.query_quiet && body.query_stamp.is_some())
            {
                return false;
            }
            body.query_quiet = body.fixed || body.sleeping;
            body.refresh_collision_speeds();
            let stamp = super::polyhedron::CoreStamp::read(body);
            if body.query_stamp.as_ref() != Some(&stamp) {
                body.query_stamp = Some(stamp);
                body.query_revision += 1;
                return true;
            }
            false
        };
        // Fixed collision cores keep their stamps between registration and
        // changes to their mass center. Visit all bodies only after those edits.
        if std::mem::take(&mut self.fixed_query_stamps_dirty) {
            for body in self.bodies.values_mut() {
                let id = body.id;
                if refresh_stamp(body) {
                    self.event_queue.mark_body_dirty(id);
                }
            }
        } else {
            for &id in self.movable_ids.iter() {
                if refresh_stamp(self.bodies.get_mut(&id).unwrap()) {
                    self.event_queue.mark_body_dirty(id);
                }
            }
        }
        self.broadphase.prepare_with_listeners(
            &self.bodies,
            &self.movable_ids,
            self.clock.time_seconds,
            self.psi,
            (self.next_psi_nominal - self.clock.time_seconds).max(0.),
            |phase, body, key| {
                blocked(
                    phase,
                    &self.bodies,
                    &self.caches.poly_queue,
                    &self.sphere_queries,
                    body,
                    key,
                    &[],
                )
            },
        );
        if self.broadphase.has_clock_updates() {
            for id in self.broadphase.drain_clock_updates() {
                if let Some(body) = self.bodies.get_mut(&id) {
                    body.clock_revision += 1;
                    self.event_queue.mark_body_dirty(id);
                }
            }
        }
        // These caches only acquire entries through an overlap delegator.
        // recheck_ov_element visits only invalidated delegators and deletes
        // their mindists immediately on overlap end (ivp_mindist.cxx,
        // 0x10017552–0x10017579). Even if another body re-establishes an
        // overlap in the same prepare pass (potentially with a flipped owner),
        // the old watcher and mindist caches must still be retired first.
        let mut retired_listeners = Vec::new();
        if self.broadphase.has_removed_overlaps() {
            for (a, b) in self.broadphase.take_removed_overlaps() {
                // The broadphase runs first here. Preserve slots spent before
                // the overlap watcher retired this pair, including the surface
                // parent and any of its earlier children.
                for (sphere, mesh) in [(a, b), (b, a)] {
                    if let Some(watch) = self.broadphase.overlap_dispatch(sphere)
                        && let Some(clock) = self.broadphase.clock_ref(sphere)
                        && let Some(q) = self.sphere_queries.get(&(sphere, mesh))
                    {
                        if self.bodies[&mesh].fixed
                            && matches!(self.bodies[&mesh].shape, Shape::TriangleMesh(_))
                        {
                            q.lifecycle.visit_listeners_before(
                                clock,
                                watch.min(clock.next()),
                                super::mindist::HULL_DISPATCH_LIMIT,
                                |key| retired_listeners.push((sphere, key)),
                            );
                        } else if let Some(key) = q.convex_lifecycle.terminal_key(0, clock)
                            && key < watch
                            && key < clock.next()
                            && !self.caches.invalid_convex.contains_key(
                                &super::polyhedron::LedgePair::sphere_convex(
                                    &self.bodies[&sphere],
                                    &self.bodies[&mesh],
                                ),
                            )
                        {
                            retired_listeners.push((sphere, key));
                        }
                    }
                }
                self.caches
                    .invalid_convex
                    .extract_if(super::polyhedron::LedgePair::ledges_for(a, b), |_, _| true)
                    .for_each(drop);
                for (sphere, mesh) in [(a, b), (b, a)] {
                    self.caches.sphere_compounds.remove(&(sphere, mesh));
                    self.sphere_queries.remove(&(sphere, mesh));
                    self.convex_face_roots
                        .get_mut()
                        .unwrap()
                        .remove(&(sphere, mesh));
                    self.caches.poly_queue.remove_bodies(sphere, mesh);
                    self.caches.poly_features.remove_bodies(sphere, mesh);
                }
                self.caches.convex_compounds.remove(&(a, b));
                self.event_queue.mark_dirty(a, b);
            }
        }
        let now = self.clock.time_seconds;
        let psi = self.psi;
        let horizon = (self.next_psi_nominal - now).max(0.);
        let bulk_psi = now == self.clock.last_psi_seconds;
        let trace_window = super::trace::settings()
            .query
            .is_some_and(|start| now >= start && now < start + 100.);
        // Only registered collision proxies participate in overlap
        // dispatch (enable_collision_detection_for_object, 0x10017749).
        let mut invalidated = Vec::new();
        let mut overlap_results = Vec::new();
        let mut terminal_slots = Vec::new();
        for id in self.broadphase.spheres() {
            let sphere = &self.bodies[&id];
            let Shape::Sphere(radius) = sphere.shape else {
                continue;
            };
            let sphere_clock = self.broadphase.clock_ref(sphere.id);
            // Visit the overlap delegators in body-ID order. A moving mesh
            // can reach a stationary sphere within this PSI.
            let mut neighbors = self.broadphase.neighbors(sphere.id);
            let overlap = self.broadphase.overlap_dispatch(sphere.id);
            let mut dispatch = super::mindist::HullDispatch::new(overlap);
            for &(body, key) in &retired_listeners {
                if body == sphere.id {
                    dispatch.reserve_terminal(key);
                }
            }
            while let Some(id) = neighbors.next().or_else(|| dispatch.next_mesh()) {
                let mesh = &self.bodies[&id];
                if ((sphere.fixed || sphere.sleeping) && (mesh.fixed || mesh.sleeping))
                    || !mesh.collision_enabled
                    || (!sphere.group.is_empty() && sphere.group == mesh.group)
                {
                    continue;
                }
                let (is_convex, surface) = match &mesh.shape {
                    Shape::TriangleMesh(surface) => (false, surface),
                    Shape::Convex(surface) => (true, surface),
                    _ => continue,
                };
                let revival = if !is_convex {
                    self.broadphase.pair_revived_at(sphere.id, mesh.id)
                } else {
                    None
                };
                let mesh_clock = self.broadphase.clock_ref(mesh.id);
                let mut pair_stamp = None;
                let mut delivery = None;
                if let Some(existing) = self.sphere_queries.get(&(sphere.id, mesh.id)) {
                    let revival_changed = revival.is_some() && existing.revival != revival;
                    if !dispatch.resuming
                        && !revival_changed
                        && !existing.convex_recheck
                        && existing.dirty.is_empty()
                    {
                        if existing.exact.is_empty()
                            && let (Some(sc), Some(mc)) = (sphere_clock, mesh_clock)
                            && existing.lifecycle.is_hull_quiet([sc, mc])
                            && (!is_convex
                                || existing.convex_lifecycle.is_terminal_hull_quiet([sc, mc]))
                        {
                            continue;
                        }
                        let stamp = super::polyhedron::stamp(self.query_context(), sphere, mesh);
                        if existing.stamp.as_ref() == Some(&stamp) {
                            continue;
                        }
                        pair_stamp = Some(stamp);
                    }
                    if is_convex
                        && !self.caches.invalid_convex.contains_key(
                            &super::polyhedron::LedgePair::sphere_convex(sphere, mesh),
                        )
                    {
                        // A terminal has a listener on each moving core. The earlier
                        // manager can only take ownership if it actually reaches the
                        // key. Otherwise the other manager can still deliver it.
                        let due = |side,
                                   clock: Option<&super::mindist::HullClock>,
                                   body: &super::Body| {
                            let clock = clock?;
                            let key = existing.convex_lifecycle.terminal_key(side, clock)?;
                            (!body.fixed && !body.sleeping && key < clock.next()).then_some(key)
                        };
                        let sk = due(0, sphere_clock, sphere);
                        let mk = due(1, mesh_clock, mesh);
                        // Mid-step impacts commit only the managers that advanced.
                        // A moving partner can refresh this pair while the sphere
                        // still has overdue listeners left by a capped PSI scan.
                        let expired = sk.is_some() || mk.is_some();
                        let commits = |clock: Option<&super::mindist::HullClock>| {
                            clock.is_some_and(|c| c.commits_at(now, bulk_psi))
                        };
                        let sk = sk.filter(|_| commits(sphere_clock));
                        let mk = mk.filter(|_| commits(mesh_clock));
                        let reached = |body: &super::Body, key| {
                            !blocked(
                                &self.broadphase,
                                &self.bodies,
                                &self.caches.poly_queue,
                                &self.sphere_queries,
                                body,
                                key,
                                &terminal_slots,
                            )
                        };
                        let mesh_first = bulk_psi
                            && mesh.movement.hull_psi_order < sphere.movement.hull_psi_order;
                        let take_mesh = !dispatch.resuming
                            && mk.is_some_and(|k| reached(mesh, k))
                            && (mesh_first || sk.is_none_or(|k| !reached(sphere, k)));
                        if sk.is_some() || mk.is_some() {
                            delivery = Some(usize::from(take_mesh));
                        }
                        if take_mesh {
                            terminal_slots.push((mesh.id, mk.unwrap()));
                        } else if sk.is_some_and(|k| !dispatch.claim_terminal(mesh.id, k))
                            || (sk.is_none() && expired)
                        {
                            if !dispatch.resuming {
                                let stamp = pair_stamp.unwrap_or_else(|| {
                                    super::polyhedron::stamp(self.query_context(), sphere, mesh)
                                });
                                self.sphere_queries
                                    .entry_or_default((sphere.id, mesh.id))
                                    .stamp = Some(stamp);
                            }
                            continue;
                        }
                    }
                }
                let stamp = pair_stamp.unwrap_or_else(|| {
                    super::polyhedron::stamp(self.query_context(), sphere, mesh)
                });
                let queries = self.sphere_queries.entry_or_default((sphere.id, mesh.id));
                if revival.is_some() && queries.revival != revival {
                    // The overlap watcher scans immediately on construction
                    // (0x100380ac → 0x10037e30), before the waking core
                    // publishes the PSI speeds read by 0x1002d990.
                    *queries = Queries {
                        revival,
                        lifecycle: super::mindist::Lifecycle::reviving(),
                        ..Queries::default()
                    };
                }
                let changed = dispatch.resuming || queries.stamp.as_ref() != Some(&stamp);
                if !changed && !queries.convex_recheck && queries.dirty.is_empty() {
                    continue;
                }
                queries.sweep_cache.invalidate();
                if is_convex {
                    self.convex_face_roots
                        .get_mut()
                        .unwrap()
                        .remove(&(sphere.id, mesh.id));
                }
                let mut local_pose: Option<(M, V)> = None;
                if is_convex {
                    let pair = super::polyhedron::LedgePair::sphere_convex(sphere, mesh);
                    if self.caches.invalid_convex.contains_key(&pair) {
                        continue;
                    }
                    let mut intrusion = false;
                    queries.convex_inserted = !bulk_psi
                        && queries.stamp.is_none()
                        && queries.convex_handles.is_none();
                    // The directed closest feature belongs to the entire ledge.
                    // A hull-queued mindist retains it until the listener runs.
                    // As with convex pairs, an impact refresh may update the
                    // closest feature, but only the bulk PSI pass can move an
                    // existing exact query back to the hull (0x1001794d).
                    queries.convex_lifecycle.update_terminal_for_pair(
                        &self.broadphase,
                        now,
                        psi,
                        sphere,
                        mesh,
                        bulk_psi,
                        delivery,
                        || {
                            let (mut closest, handles) = match super::poly_query::point_convex_query(
                                sphere,
                                mesh,
                                surface,
                                queries.convex_handles,
                                now,
                                false,
                            ) {
                                Ok(result) => result,
                                Err(super::poly_query::QueryFailure::Intrusion(handles)) => {
                                    if !mesh.fixed && !sphere.fixed {
                                        queries.convex_handles = handles.or(queries.convex_handles);
                                        intrusion = true;
                                    }
                                    return None;
                                }
                                Err(super::poly_query::QueryFailure::Backside) => return None,
                            };
                            queries.convex_handles = Some(handles);
                            queries.convex_event_base = now;
                            closest.distance -= radius;
                            closest.plane = Some(unit(sub(closest.points[0], closest.points[1])));
                            Some(closest)
                        },
                    );
                    if intrusion {
                        let serial = self.caches.next_serial();
                        self.caches.invalid_convex.insert(pair, serial);
                        // Two newly awakened cores register the invalid pair now.
                        // Its first separating impulse comes from the next PSI.
                        if !waking.contains(&sphere.id) || !waking.contains(&mesh.id) {
                            invalidated.push(pair);
                        }
                        self.event_queue.mark_dirty(sphere.id, mesh.id);
                        continue;
                    }
                }
                queries.convex_recheck = false;
                if let (Some(sc), Some(mc)) = (sphere_clock, mesh_clock) {
                    queries.lifecycle.synchronize([sc, mc]);
                }
                // A full refresh discards pending single-feature visits. If
                // update_unit_into would exit before visiting any listener,
                // avoid detaching the checkpoint's shared map. Keep the
                // stamps and clock synchronization exactly as on a miss.
                #[cfg(feature = "search-proximity-cache")]
                if changed
                    && !is_convex
                    && !dispatch.resuming
                    && queries.exact.is_empty()
                    && queries.lifecycle.no_unit_listener_due()
                    && queries.tracked.0.len() <= queries.lifecycle.len() + 64
                    && queries.hull_features.len() <= queries.lifecycle.len() + 64
                {
                    queries.stamp = Some(stamp);
                    queries.dirty.clear();
                    queries.exact_scratch.clear();
                    queries.serial_scratch.clear();
                    continue;
                }
                let mut dirty = std::mem::take(&mut queries.dirty);
                if changed {
                    dirty.clear();
                } else if dirty.len() > 1 {
                    dirty.sort_unstable();
                }
                queries.stamp = Some(stamp);
                let mut exact = std::mem::take(&mut queries.exact_scratch);
                let mut serial_pending = std::mem::take(&mut queries.serial_scratch);
                let visit_count = usize::from(changed) + dirty.len();
                // Take the writable map once for the entire mesh dispatch.
                let tracked_store = queries.tracked.make_mut();
                let hull_features = &mut queries.hull_features;
                for visit_idx in 0..visit_count {
                    let only = if changed && visit_idx == 0 {
                        None
                    } else {
                        Some(u64::from(dirty[visit_idx - usize::from(changed)]))
                    };
                    queries.lifecycle.update_unit_into(
                        super::mindist::UpdateQuery {
                            now,
                            psi,
                            horizon,
                            bulk_psi,
                            a: sphere,
                            b: mesh,
                            surface,
                            only,
                            reciprocal_hull: None,
                            broadphase: Some(&self.broadphase),
                        },
                        &mut dispatch,
                        &mut exact,
                        |triangle, origin, limit| {
                            let (rotation, center) = *local_pose.get_or_insert_with(|| {
                                let rotation = mesh.orientation_basis();
                                (rotation, inverse(rotation, sub(sphere.origin(), mesh.origin())))
                            });
                            let (closest, nearest_feature) = triangle.closest_feature(center);
                            let radial = sub(center, closest);
                            let sq = dot(radial, radial);
                            let tracing = trace_window
                                && super::trace::settings()
                                    .query_features
                                    .as_ref()
                                    .is_none_or(|features| features.contains(&triangle.feature));
                            let make_tracked = |feature: Feature| Tracked {
                                feature,
                                serial: 0,
                                event_base: now,
                                sector_serial: 0,
                                last_collision: None,
                                collision_roots: None,
                                static_root: None,
                                face_sector: None,
                                geometry: None,
                            };
                            let stays_exact =
                                if !tracing && origin == super::mindist::QueryOrigin::Retained {
                                    let bound = radius + limit;
                                    let safe = bound - (bound * 1e-5).max(limit.abs() * 1e-5);
                                    safe > 0. && sq.is_finite() && sq <= safe * safe
                                } else {
                                    false
                                };
                            if !origin.is_new()
                                && let Some(tracked) = tracked_store.get_mut(&triangle.feature)
                            {
                                let previous_feature = tracked.feature;
                                tracked.invalidate_predictions();
                                if !feature_stationary(tracked.feature, nearest_feature) {
                                    tracked.feature = tracked
                                        .feature
                                        .advance_with_closest_feature(triangle, center, || {
                                            nearest_feature
                                        });
                                }
                                if changed {
                                    tracked.sector_serial = 0;
                                }
                                tracked.event_base = now;
                                if stays_exact {
                                    return super::mindist::QueryUpdate::StayExact;
                                }
                                let (distance, normal) = sphere_triangle_distance(
                                    radial, sq, radius, false, tracing, limit,
                                );
                                if tracing {
                                    trace_sphere_query(
                                        now,
                                        mesh.id,
                                        triangle,
                                        previous_feature,
                                        tracked.feature,
                                        center,
                                        distance,
                                    );
                                }
                                let normal = transform(rotation, normal);
                                return super::mindist::QueryUpdate::Closest(
                                    distance,
                                    Some(normal),
                                    (),
                                );
                            }
                            let previous_feature = if origin.is_new() {
                                Feature::Vertex(0)
                            } else {
                                hull_features
                                    .get(&triangle.feature)
                                    .unwrap_or(Feature::Vertex(0))
                            };
                            let next_feature = if feature_stationary(previous_feature, nearest_feature)
                            {
                                previous_feature
                            } else {
                                previous_feature.advance_with_closest_feature(
                                    triangle,
                                    center,
                                    || nearest_feature,
                                )
                            };
                            if stays_exact {
                                hull_features.remove_if_present(&triangle.feature);
                                tracked_store.insert(triangle.feature, make_tracked(next_feature));
                                return super::mindist::QueryUpdate::StayExact;
                            }
                            let (distance, normal) = sphere_triangle_distance(
                                radial,
                                sq,
                                radius,
                                origin.is_new(),
                                tracing,
                                limit,
                            );
                            if tracing {
                                trace_sphere_query(
                                    now,
                                    mesh.id,
                                    triangle,
                                    previous_feature,
                                    next_feature,
                                    center,
                                    distance,
                                );
                            }
                            let far_hull = !tracing
                                && origin != super::mindist::QueryOrigin::Revival
                                && distance > (limit + 0.01).max(0.05)
                                && f64::from(distance as f32) > limit;
                            if far_hull {
                                tracked_store.remove(&triangle.feature);
                                hull_features.insert(triangle.feature, next_feature);
                            } else {
                                hull_features.remove_if_present(&triangle.feature);
                                if tracked_store.is_empty() && changed {
                                    tracked_store.reserve(surface.triangle_count().min(16));
                                }
                                tracked_store.insert(triangle.feature, make_tracked(next_feature));
                            }
                            let normal = transform(rotation, normal);
                            super::mindist::QueryUpdate::Closest(distance, Some(normal), ())
                        },
                    );
                    if bulk_psi && only.is_none() && !dispatch.resuming {
                        // On bulk PSI refreshes, `exact` is already sorted by
                        // `triangle.feature` and contains the complete exact set.
                        let unchanged = queries.exact.len() == exact.len()
                            && queries
                                .exact
                                .iter()
                                .zip(&exact)
                                .all(|(&(f, o, _), &(t, ord))| f == t.feature && o == ord);
                        if !unchanged {
                            serial_pending.clear();
                            let mut prev_idx = 0usize;
                            let prev_exact = &queries.exact;
                            for &(triangle, order) in &exact {
                                let f = triangle.feature;
                                while prev_idx < prev_exact.len() && prev_exact[prev_idx].0 < f {
                                    prev_idx += 1;
                                }
                                let previous = if prev_idx < prev_exact.len()
                                    && prev_exact[prev_idx].0 == f
                                {
                                    Some(prev_exact[prev_idx].1)
                                } else {
                                    None
                                };
                                if previous != Some(order) {
                                    serial_pending.push((f, order));
                                }
                            }
                            if !serial_pending.is_empty() {
                                if serial_pending.len() > 1 {
                                    serial_pending.sort_unstable_by_key(|&(_, order)| order);
                                }
                                for &(f, _) in &serial_pending {
                                    self.proximity_serial += 1;
                                    tracked_store.get_mut(&f).unwrap().serial =
                                        self.proximity_serial;
                                }
                            }
                            queries.exact.clear();
                            queries.exact.extend(
                                exact
                                    .iter()
                                    .map(|&(triangle, order)| (triangle.feature, order, triangle)),
                            );
                        }
                    } else {
                        queries
                            .exact
                            .retain(|&(f, _, _)| queries.lifecycle.is_exact(f));
                        if exact.len() > 1 {
                            exact.sort_by_key(|(_, order)| *order);
                        }
                        for &(triangle, order) in &exact {
                            let previous = match queries
                                .exact
                                .binary_search_by_key(&triangle.feature, |&(f, _, _)| f)
                            {
                                Ok(slot) => {
                                    let prev = queries.exact[slot].1;
                                    queries.exact[slot] = (triangle.feature, order, triangle);
                                    Some(prev)
                                }
                                Err(slot) => {
                                    queries
                                        .exact
                                        .insert(slot, (triangle.feature, order, triangle));
                                    None
                                }
                            };
                            if previous != Some(order) {
                                self.proximity_serial += 1;
                                tracked_store
                                    .get_mut(&triangle.feature)
                                    .unwrap()
                                    .serial = self.proximity_serial;
                            }
                        }
                    }
                }
                if tracked_store.len() > queries.lifecycle.len() + 64 {
                    let lifecycle = &queries.lifecycle;
                    tracked_store.retain(|&f, _| lifecycle.contains(f));
                }
                if hull_features.len() > queries.lifecycle.len() + 64 {
                    let lifecycle = &queries.lifecycle;
                    hull_features.retain(|&f, _| lifecycle.contains(f));
                }
                exact.clear();
                queries.exact_scratch = exact;
                serial_pending.clear();
                queries.serial_scratch = serial_pending;
                dirty.clear();
                queries.dirty = dirty;
            }
            if overlap.is_some() {
                overlap_results.push((sphere.id, dispatch.overlap_pending()));
            }
        }
        self.broadphase.terminal_slots.extend(terminal_slots);
        for (id, pending) in overlap_results {
            self.broadphase.finish_overlap_dispatch(id, pending);
        }
        for pair in invalidated {
            super::polyhedron::queue_movable_rescue(self, pair)?;
        }
        Ok(())
    }
    pub(super) fn exact_sphere_triangles(
        &self,
        sphere: u32,
        mesh: u32,
    ) -> impl Iterator<Item = Triangle> + '_ {
        self.sphere_queries
            .get(&(sphere, mesh))
            .into_iter()
            .flat_map(|queries| queries.lifecycle.exact_triangles())
    }

    pub(super) fn scheduled_sphere_triangles(
        &self,
        sphere: u32,
        mesh: u32,
    ) -> impl Iterator<Item = Triangle> + '_ {
        // The fixed-surface sweep reads the published exact list directly
        // (Physics_RT.dll 0x10017770). Hull listeners use their own queues.
        self.sphere_queries
            .get(&(sphere, mesh))
            .into_iter()
            .flat_map(|queries| queries.exact.iter().map(|&(_, _, triangle)| triangle))
    }

    pub(super) fn sphere_query_is_exact(&self, sphere: u32, mesh: u32, feature: u32) -> bool {
        if self
            .bodies
            .get(&sphere)
            .is_some_and(|b| matches!(b.shape, Shape::Compound(_)))
            || self
                .bodies
                .get(&mesh)
                .is_some_and(|b| matches!(b.shape, Shape::Compound(_)))
        {
            // Compound leaves have independent geometry but no sphere query
            // manager yet. Their existing analytic sweep remains available.
            return true;
        }
        self.sphere_queries.get(&(sphere, mesh)).is_some_and(|q| {
            q.exact
                .binary_search_by_key(&feature, |&(f, _, _)| f)
                .is_ok()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Feature, Triangle};

    #[test]
    fn nearly_symmetric_walk_spills_the_squared_edge_length() {
        let triangle = Triangle {
            vertices: [
                [0., 1.244444_f32 as f64, 0.],
                [
                    -2.0044_f32 as f64,
                    1.458034_f32 as f64,
                    -0.353429_f32 as f64,
                ],
                [-2.0044_f32 as f64, 1.458034_f32 as f64, 0.35343_f32 as f64],
            ],
            feature: 0,
        };
        let face = |z| {
            Feature::Vertex(0).advance(&triangle, [-0.09153693498501525, 3.9839430300098684, z])
        };
        assert_eq!(face(8.753556810493033e-8), Feature::Face(2));
        assert_eq!(face(0.), Feature::Face(0));
    }

    #[test]
    fn symmetric_vertex_walk_selects_the_incoming_edge_on_a_tie() {
        let triangle = Triangle {
            vertices: [[0., 0., 0.], [2., -1., 0.], [2., 1., 0.]],
            feature: 0,
        };
        let face = |y| Feature::Vertex(0).advance(&triangle, [1., y, 2.]);
        assert_eq!(face(-0.01), Feature::Face(0));
        assert_eq!(face(0.), Feature::Face(2));
        assert_eq!(face(0.01), Feature::Face(2));
    }
}
