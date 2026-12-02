//! Persistent closest features are also the coordinate frames of friction.
//! Querying the same face afresh at impact loses the edge that led into it.
use super::{CowFlatMap, PhysicsWorld, Shape, collision::Triangle, math::*};
use std::cell::OnceCell;
use std::sync::Arc;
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
pub(super) struct Queries {
    stamp: Option<super::polyhedron::PairStamp>,
    lifecycle: super::mindist::Lifecycle,
    revival: Option<f64>,
    /// Compact feature-sorted exact triangles (replaces per-pair `BTreeMap`).
    pub(super) exact: Vec<(u32, u64, Triangle)>,
    pub(super) tracked: CowFlatMap<u32, Tracked>,
    pub(super) sweep_cache: SweepActiveCache,
    exact_scratch: Vec<(Triangle, u64)>,
    convex_lifecycle: super::mindist::Lifecycle<()>,
    convex_handles: Option<[super::poly_query::Handle; 2]>,
    convex_event_base: f64,
    convex_recheck: bool,
    pub dirty: Vec<u32>,
}

impl Queries {
    pub(super) fn rebase_clock(&mut self, old_time: f64) {
        self.stamp = None;
        self.revival = self.revival.map(|t| (t - old_time).min(0.));
        self.lifecycle.rebase_clock(old_time);
        self.convex_lifecycle.rebase_clock(old_time);
        self.convex_event_base = (self.convex_event_base - old_time).min(0.);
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
            sweep_cache: SweepActiveCache::default(),
            exact_scratch: Vec::new(),
            convex_lifecycle: self.convex_lifecycle.clone(),
            convex_handles: self.convex_handles,
            convex_event_base: self.convex_event_base,
            convex_recheck: self.convex_recheck,
            dirty: self.dirty.clone(),
        }
    }
}
#[derive(Clone, Debug)]
pub(super) struct Tracked {
    pub feature: Feature,
    pub serial: u64,
    pub event_base: f64,
    pub sector_recheck: bool,
    pub last_collision: Option<f64>,
    pub collision_roots: Option<super::ccd::CollisionRoots>,
    // One absolute prediction for the retained vertex or face.
    pub static_root: Option<Option<f64>>,
    pub face_sector: Option<Option<super::ccd::FaceSector>>,
    pub geometry: Option<Arc<super::ccd::StaticTriangleGeometry>>,
}
impl Tracked {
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
            let (a, b) = feature.edge_vertices();
            let edge = sub(vertices[b], vertices[a]);
            let offset = sub(point, vertices[a]);
            feature = match feature {
                Self::Vertex(_) => {
                    let direction = if code < 3 { 1 } else { 2 };
                    let mut best = None;
                    let mut gradient = 0.;
                    for candidate in [(a + direction) % 3, (a + 3 - direction) % 3] {
                        let v = sub(vertices[candidate], vertices[a]);
                        let g = dot(offset, v) / length(v);
                        if g > gradient {
                            gradient = g;
                            best = Some(candidate);
                        }
                    }
                    let Some(next) = best else {
                        return feature;
                    };
                    Self::Edge(Self::directed(next, a))
                }
                Self::Edge(_) => {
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
                tracked.sector_recheck = sector;
                query.sweep_cache.invalidate();
                if !query.dirty.contains(&feature) {
                    query.dirty.push(feature);
                }
            }
        }
    }

    pub(super) fn recheck_sphere_hull(&mut self, [sphere, hull]: [u32; 2]) {
        if let Some(query) = self.sphere_queries.get_mut(&(sphere, hull)) {
            query.convex_recheck = true;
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
        let previous = self
            .sphere_queries
            .get(&(sphere.id, hull.id))?
            .convex_handles?[1];
        if previous.kind != 2 || (previous.edge / 3) as u64 != key.feature {
            return None;
        }
        let (current, _) = self.sphere_hull_feature(sphere, hull, mesh)?;
        (current.kind == 2).then_some((current.edge / 3) as u64)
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

    pub(super) fn refresh_proximities(&mut self, _dt: f64) {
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
        self.broadphase.prepare(
            &self.bodies,
            self.clock.time_seconds,
            self.psi,
            (self.next_psi_nominal - self.clock.time_seconds).max(0.),
        );
        for id in self.broadphase.drain_clock_updates() {
            if let Some(body) = self.bodies.get_mut(&id) {
                body.clock_revision += 1;
                self.event_queue.mark_body_dirty(id);
            }
        }
        // These caches only acquire entries through an overlap delegator.
        // recheck_ov_element visits only invalidated delegators and deletes
        // their mindists immediately on overlap end (ivp_mindist.cxx,
        // 0x10017552–0x10017579). Even if another body re-establishes an
        // overlap in the same prepare pass (potentially with a flipped owner),
        // the old watcher and mindist caches must still be retired first.
        for (a, b) in self.broadphase.take_removed_overlaps() {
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
        let now = self.clock.time_seconds;
        let psi = self.psi;
        let horizon = (self.next_psi_nominal - now).max(0.);
        let bulk_psi = now == self.clock.last_psi_seconds;
        let trace_window = super::trace::settings()
            .query
            .is_some_and(|start| now >= start && now < start + 100.);
        // Only registered collision proxies participate in overlap
        // dispatch (enable_collision_detection_for_object, 0x10017749).
        for id in self.broadphase.spheres() {
            let sphere = &self.bodies[&id];
            let Shape::Sphere(radius) = sphere.shape else {
                continue;
            };
            // Visit the overlap delegators in body-ID order. A moving mesh
            // can reach a stationary sphere within this PSI.
            for id in self.broadphase.neighbors(sphere.id) {
                let mesh = &self.bodies[&id];
                if ((sphere.fixed || sphere.sleeping) && (mesh.fixed || mesh.sleeping))
                    || !mesh.collision_enabled
                    || (!sphere.group.is_empty() && sphere.group == mesh.group)
                {
                    continue;
                }
                let (Shape::TriangleMesh(surface) | Shape::Convex(surface)) = &mesh.shape else {
                    continue;
                };
                let stamp = super::polyhedron::stamp(self.query_context(), sphere, mesh);
                let revival = if matches!(mesh.shape, Shape::TriangleMesh(_)) {
                    self.broadphase.pair_revived_at(sphere.id, mesh.id)
                } else {
                    None
                };
                if let Some(existing) = self.sphere_queries.get(&(sphere.id, mesh.id)) {
                    let revival_changed = revival.is_some() && existing.revival != revival;
                    if !revival_changed
                        && existing.stamp.as_ref() == Some(&stamp)
                        && !existing.convex_recheck
                        && existing.dirty.is_empty()
                    {
                        continue;
                    }
                }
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
                let changed = queries.stamp.as_ref() != Some(&stamp);
                if !changed && !queries.convex_recheck && queries.dirty.is_empty() {
                    continue;
                }
                queries.sweep_cache.invalidate();
                self.convex_face_roots
                    .get_mut()
                    .unwrap()
                    .remove(&(sphere.id, mesh.id));
                let local_pose = OnceCell::new();
                let threshold = OnceCell::new();
                let clocks = self.broadphase.clocks(sphere.id, mesh.id);
                if matches!(mesh.shape, Shape::Convex(_)) {
                    // The directed closest feature belongs to the entire ledge.
                    // A hull-queued mindist retains it until the listener runs.
                    queries.convex_lifecycle.update_terminal_for_pair(
                        &self.broadphase,
                        now,
                        psi,
                        sphere,
                        mesh,
                        true,
                        || {
                            let (mut closest, handles) = super::poly_query::point_convex(
                                sphere,
                                mesh,
                                surface,
                                queries.convex_handles,
                                now,
                            )?;
                            queries.convex_handles = Some(handles);
                            queries.convex_event_base = now;
                            closest.distance -= radius;
                            closest.plane = Some(unit(sub(closest.points[0], closest.points[1])));
                            Some(closest)
                        },
                    );
                }
                queries.convex_recheck = false;
                if let Some(clocks) = clocks {
                    queries.lifecycle.synchronize(clocks);
                }
                let mut dirty = std::mem::take(&mut queries.dirty);
                if changed {
                    dirty.clear();
                } else if dirty.len() > 1 {
                    dirty.sort_unstable();
                }
                queries.stamp = Some(stamp);
                let mut exact = std::mem::take(&mut queries.exact_scratch);
                let visit_count = usize::from(changed) + dirty.len();
                for visit_idx in 0..visit_count {
                    let only = if changed && visit_idx == 0 {
                        None
                    } else {
                        Some(u64::from(dirty[visit_idx - usize::from(changed)]))
                    };
                    let tracked_map = &mut queries.tracked;
                    queries.lifecycle.update_unit_into(
                        now,
                        psi,
                        horizon,
                        bulk_psi,
                        sphere,
                        mesh,
                        surface,
                        only,
                        None,
                        Some(&self.broadphase),
                        &mut exact,
                        |triangle, origin| {
                            use crate::numerics::{load, square_root, store_double};
                            let &(rotation, center) = local_pose.get_or_init(|| {
                                let rotation = mesh.orientation_basis();
                                (rotation, inverse(rotation, sub(sphere.origin(), mesh.origin())))
                            });
                            if origin.is_new() {
                                tracked_map.remove(&triangle.feature);
                            }
                            let tracked = tracked_map
                                .get_or_insert_with(triangle.feature, || Tracked {
                                    feature: Feature::Vertex(0),
                                    serial: 0,
                                    event_base: now,
                                    sector_recheck: false,
                                    last_collision: None,
                                    collision_roots: None,
                                    static_root: None,
                                    face_sector: None,
                                    geometry: None,
                                });
                            let previous_feature = tracked.feature;
                            tracked.invalidate_predictions();
                            let (closest, nearest_feature) = triangle.closest_feature(center);
                            tracked.feature = tracked.feature.advance_with_closest_feature(
                                triangle,
                                center,
                                || nearest_feature,
                            );
                            if changed {
                                tracked.sector_recheck = false;
                            }
                            tracked.event_base = now;
                            let radial = sub(center, closest);
                            let tracing = trace_window
                                && super::trace::settings()
                                    .query_features
                                    .as_ref()
                                    .is_none_or(|features| features.contains(&triangle.feature));
                            let (distance, normal) = if !tracing {
                                // Admission alone compares the unspilled gap. A
                                // binary32 interval entirely on one side of that
                                // threshold gives the same decision and hull key.
                                super::ccd::rounded_edge_projection(
                                    dot(radial, radial),
                                    1.,
                                    radial.map(|v| -v),
                                    radius,
                                )
                                .filter(|(gap, _)| {
                                    !origin.is_new() || {
                                        let limit = *threshold.get_or_init(|| {
                                            super::mindist::exact_threshold(
                                                psi,
                                                sphere.collision_speeds(),
                                                mesh.collision_speeds(),
                                            )
                                        });
                                        f64::from(gap.next_down()) > limit
                                            || f64::from(gap.next_up()) <= limit
                                    }
                                })
                                .map(|(gap, normal)| (f64::from(gap), normal))
                            } else {
                                None
                            }
                            .unwrap_or_else(|| {
                                let delta = radial.map(load);
                                let square = ((delta[0] * delta[0]) + (delta[1] * delta[1]))
                                    + (delta[2] * delta[2]);
                                (
                                    store_double(square_root(square) - load(radius)),
                                    super::ccd::normalized_single(radial, square, 4).map(f64::from),
                                )
                            });
                            if tracing {
                                eprintln!(
                                    "SPHERE_QUERY time={now} mesh={} feature={} previous={previous_feature:?} next={:?} center={center:?} distance={distance} vertices={:?}",
                                    mesh.id,
                                    triangle.feature,
                                    tracked.feature,
                                    triangle.vertices
                                );
                            }
                            let normal = transform(rotation, normal);
                            super::mindist::QueryUpdate::Closest(distance, Some(normal), ())
                        },
                    );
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
                            queries.tracked.get_mut(&triangle.feature).unwrap().serial =
                                self.proximity_serial;
                        }
                    }
                }
                exact.clear();
                queries.exact_scratch = exact;
                dirty.clear();
                queries.dirty = dirty;
            }
        }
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
