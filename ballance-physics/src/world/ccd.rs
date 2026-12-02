//! Feature collision events use the engine's rasterized bracket and secant solve.
//! The f32 mindist length is an input to scheduling, not an exact plane distance.
use super::{
    Body, PhysicsWorld,
    collision::{Triangle, physics_planes},
    math::*,
    motion::{CollisionSpeeds, LinearAnchor},
    proximity::Tracked,
};
use crate::numerics::Extended as E;
use crate::numerics::{
    add, inverse_sqrt_correction, load, load_single, mul, square_root, store_double, store_single,
    sub, sub_double,
};
use std::cell::{Cell, OnceCell};
use std::sync::{Arc, OnceLock};

#[derive(Clone, Copy)]
pub(super) struct SweepClock {
    pub time_seconds: f64,
    pub last_psi_seconds: f64,
    pub psi: f64,
    pub next_psi_nominal: f64,
}

impl SweepClock {
    #[inline]
    pub(super) fn from_world(world: &PhysicsWorld) -> Self {
        Self {
            time_seconds: world.clock.time_seconds,
            last_psi_seconds: world.clock.last_psi_seconds,
            psi: world.psi,
            next_psi_nominal: world.next_psi_nominal,
        }
    }

    #[inline]
    pub(super) fn from_query(ctx: super::QueryContext<'_>) -> Self {
        Self {
            time_seconds: ctx.time_seconds,
            last_psi_seconds: ctx.last_psi_seconds,
            psi: ctx.psi,
            next_psi_nominal: ctx.next_psi_nominal,
        }
    }

    #[inline]
    pub(super) fn queued_time(self, time: f64) -> f64 {
        let psi = self.last_psi_seconds;
        psi + f64::from((time - psi) as f32)
    }
}

pub(super) enum TrackedAccess<'a> {
    Read(&'a Tracked),
    Mut(&'a mut Tracked),
}

impl<'a> TrackedAccess<'a> {
    #[inline]
    fn as_ref(&self) -> &Tracked {
        match self {
            Self::Read(t) => t,
            Self::Mut(t) => t,
        }
    }

    #[inline]
    fn as_mut(&mut self) -> Option<&mut Tracked> {
        match self {
            Self::Read(_) => None,
            Self::Mut(t) => Some(t),
        }
    }
}

pub(super) struct StaticSurface<'a> {
    body: &'a Body,
    sphere: &'a Body,
    origin: V,
    anchor: LinearAnchor,
    basis: OnceCell<M>,
    motion: OnceCell<LocalMotion>,
    speeds: OnceCell<[CollisionSpeeds; 2]>,
    world_base: Cell<Option<(u64, V)>>,
    local_base: Cell<Option<(u64, V)>>,
}

struct LocalMotion {
    position: V,
    velocity: V,
}

impl<'a> StaticSurface<'a> {
    pub fn new(body: &'a Body, sphere: &'a Body, origin: V) -> Self {
        Self {
            body,
            sphere,
            origin,
            anchor: sphere.linear_anchor(),
            basis: OnceCell::new(),
            motion: OnceCell::new(),
            speeds: OnceCell::new(),
            world_base: Cell::new(None),
            local_base: Cell::new(None),
        }
    }

    fn basis(&self) -> M {
        // Reuse the same local-to-world basis for this fixed-pose event
        // traversal. Its conversion follows the matrix used by the
        // original BF and sector routines (0x1002b408 and 0x1002d49b).
        *self.basis.get_or_init(|| self.body.orientation_basis())
    }

    fn local_motion(&self) -> &LocalMotion {
        self.motion.get_or_init(|| {
            let anchor = &self.anchor;
            let matrix = self.basis();
            LocalMotion {
                position: self.local_position_at_base(anchor.time),
                velocity: inverse(matrix, anchor.velocity.map(f64::from)),
            }
        })
    }

    fn position_at_base(&self, time: f64) -> V {
        // IVP reuses object poses at the same time code. This traversal
        // keeps the sampled translation while both core anchors stay fixed.
        // ivp_cache_object.hxx; cache translation at 0x10018b3c–0x10018b8d.
        let key = time.to_bits();
        if let Some((cached, position)) = self.world_base.get()
            && cached == key
        {
            return position;
        }
        let position = self.anchor.position_at(time);
        self.world_base.set(Some((key, position)));
        position
    }

    fn local_position_at_base(&self, time: f64) -> V {
        let key = time.to_bits();
        if let Some((cached, position)) = self.local_base.get()
            && cached == key
        {
            return position;
        }
        let position = inverse(
            self.basis(),
            super::math::sub(self.position_at_base(time), self.origin),
        );
        self.local_base.set(Some((key, position)));
        position
    }

    fn speeds(&self) -> [CollisionSpeeds; 2] {
        *self
            .speeds
            .get_or_init(|| [self.sphere.collision_speeds(), self.body.collision_speeds()])
    }
}

fn div(a: E, b: E) -> E {
    a / b
}
fn dot(a: V, b: V) -> E {
    add(
        add(mul(load(a[2]), load(b[2])), mul(load(a[1]), load(b[1]))),
        mul(load(a[0]), load(b[0])),
    )
}

fn queued_time(world: &PhysicsWorld, time: f64) -> f64 {
    let psi = world.clock.last_psi_seconds;
    psi + f64::from((time - psi) as f32)
}

pub(super) fn sphere_pair_query(
    a: &Body,
    b: &Body,
    radius: f32,
    time: f64,
) -> super::polyhedron::Closest {
    use super::polyhedron::{Closest, Feature};

    // minimize_BB (ivp_mindist_minimize.cxx, 0x1001a370) stores the
    // center difference as floats before squaring it (0x1001a452).
    let points = [a.object_pose(time).0, b.object_pose(time).0];
    let delta = std::array::from_fn(|axis| {
        f64::from(store_single(sub(
            load(points[0][axis]),
            load(points[1][axis]),
        )))
    });
    let square = squared(delta);
    let inverse = if square > load(1e-19) {
        inverse_sqrt(square, 4)
    } else {
        load(1.)
    };
    let distance = sub(mul(square, inverse), load_single(radius));
    let normal = delta.map(|axis| f64::from(store_single(mul(load(axis), inverse))));
    Closest {
        a: Feature::Point([0.; 3]),
        b: Feature::Point([0.; 3]),
        points,
        distance: f64::from(store_single(distance)),
        first: 0,
        plane: Some(normal),
    }
}

pub(super) fn sphere_event(
    clock: SweepClock,
    a: &Body,
    b: &Body,
    radius: f32,
    query: &super::polyhedron::Closest,
    short_retry: bool,
) -> Option<f64> {
    let start = clock.time_seconds;
    let end = clock.next_psi_nominal;
    let initial_delta = super::math::sub(query.points[1], query.points[0]);
    let direction = normalized(initial_delta, 4);
    let (sa, sb) = (a.collision_speeds(), b.collision_speeds());
    let speed = super::polyhedron::projected_speed(a, b, query.plane.unwrap(), sa, sb);
    let reachable = add(
        load(super::COLLISION_DISTANCE),
        mul(load(speed), load(end - start)),
    );
    if speed < 1e-19 || load(query.distance) >= reachable {
        return None;
    }
    // calc_next_event_BB (0x1002c670) samples the two centers and passes
    // the current collision threshold and penetration margin to the solver.
    let radius = f64::from(radius);
    let threshold = radius + super::COLLISION_DISTANCE;
    let surface = f64::from(0.001_f32);
    let initial = point_pair_value(query.points[0], query.points[1], direction);
    let sample = |time| point_pair_value(a.pose_at(time).0, b.pose_at(time).0, direction);
    let mut event = collision_event(
        start,
        end,
        threshold,
        surface + radius * 0.5,
        speed,
        initial,
        &sample,
    )?;
    if event - start < f64::from(1e-6_f32) {
        let worst = add(
            add(load_single(sa.0), load_single(sb.0)),
            add(load_single(sa.2), load_single(sb.2)),
        );
        event = collision_retry(
            start,
            clock.psi,
            sub(load(query.distance), load(surface)),
            worst,
            short_retry,
        );
    }
    (event < end).then_some(event)
}

// update_exact_mindist_events delays a solver result at the current query
// time before storing its f32 time-queue key (0x10017ba9, 0x10017c1d).
fn collision_retry(base: f64, psi: f64, margin: E, speed: E, short: bool) -> f64 {
    let (factor, epsilon, minimum) = if short {
        (0.1_f32, 1e-7_f32, 1e-5_f32)
    } else {
        (1.0_f32, 1e-4_f32, 1e-3_f32)
    };
    let next = if margin >= load(1e-12) && speed > load(0.) {
        add(
            add(load(base), div(mul(margin, load_single(factor)), speed)),
            mul(load(psi), load_single(epsilon)),
        )
    } else {
        add(load(base), mul(load(psi), load_single(minimum)))
    };
    store_double(next)
}

// IVP_3D_Solver_DISTANCE_OF_TWO_POINTS::get_value (0x1002ab30) also
// tests a virtual plane to detect a crossing between raster ticks.
fn point_pair_value(a: V, b: V, direction: V) -> f64 {
    store_double(point_pair_value_wide(a, b, direction))
}

pub(super) fn point_pair_value_wide(a: V, b: V, direction: V) -> E {
    let d: [E; 3] = std::array::from_fn(|i| sub_double(b[i], a[i]));
    let square = load(store_double(add(
        add(mul(d[1], d[1]), mul(d[2], d[2])),
        mul(d[0], d[0]),
    )));
    let projected = mul(
        add(
            add(mul(d[1], load(direction[1])), mul(d[2], load(direction[2]))),
            mul(d[0], load(direction[0])),
        ),
        load_single(1.2_f32),
    );
    if projected < load(0.)
        || mul(projected, projected) < square
        || projected.is_nan()
        || square.is_nan()
    {
        projected
    } else {
        square_root(square)
    }
}

// A ball tracking a vertex also schedules entry into either adjacent edge's
// sector. The new feature can persist until the next PSI calls the face solver.
pub(super) fn vertex_transition(
    clock: SweepClock,
    surface: &StaticSurface<'_>,
    triangle: &Triangle,
    tracked: &mut TrackedAccess<'_>,
    limit: f64,
    cache_root: bool,
) -> Option<f64> {
    if !matches!(
        tracked.as_ref().feature,
        super::proximity::Feature::Vertex(_)
    ) {
        return None;
    }
    // calc_next_event_BP predicts the sector crossing during the query
    // update (0x1002c61e). The dispatcher tests that prediction against
    // its current time without changing the solve interval.
    let selected = if cache_root && let Some(tracked) = tracked.as_mut() {
        if let Some(cached) = tracked.static_root {
            cached
        } else {
            let value = vertex_sector_root(clock, surface, triangle, tracked);
            tracked.static_root = Some(value);
            value
        }
    } else {
        vertex_sector_root(clock, surface, triangle, tracked.as_ref())
    }?;
    let now = clock.time_seconds;
    // The time manager delivers each min-list entry at its f32 queue key,
    // including other queries queued at the timestamp just processed.
    // A query already rechecked at that timestamp must use its new schedule.
    let same_queue_time = clock.queued_time(selected) == now && tracked.as_ref().event_base < now;
    let elapsed = if same_queue_time { 0. } else { selected - now };
    (elapsed <= limit && (same_queue_time || elapsed > 1e-9)).then_some(elapsed)
}

fn vertex_sector_root(
    clock: SweepClock,
    surface: &StaticSurface<'_>,
    triangle: &Triangle,
    tracked: &Tracked,
) -> Option<f64> {
    let mesh = surface.body;
    let sphere = surface.sphere;
    let (vertex, next) = tracked.feature.edge_vertices();
    let anchor = &surface.anchor;
    let start = tracked.event_base.max(anchor.time);
    let end = clock.next_psi_nominal;
    let position = |time| anchor.position_at(time);
    let matrix = surface.basis();
    let point = add_world(surface.origin, transform(matrix, triangle.vertices[vertex]));
    let speed = f64::from(surface.speeds()[0].0);
    let offset = super::math::sub(point, surface.position_at_base(start));
    let length = square_root(squared(offset));
    if length <= load(0.) {
        return None;
    }
    let distance = store_single(sub(length, load(sphere.radius())));
    let normal = offset.map(|v| f64::from(store_single(div(load(v), length))));
    let closing = dot(anchor.velocity.map(f64::from), normal);
    // The event manager first checks whether the current separation can
    // reach collision distance during this PSI. This also gates sector events.
    let reachable = add(
        load(super::COLLISION_DISTANCE),
        mul(closing, load(end - start)),
    );
    if load_single(distance) > reachable {
        return None;
    }
    let max_distance = f64::from(distance) + speed * (end - start);
    let inverse_diameter = f64::from(0.5_f32 / mesh.radius() as f32);
    let margin =
        -(max_distance * max_distance).min(super::COLLISION_DISTANCE.powi(2)) * inverse_diameter;
    let mut selected = end;
    for other in [3 - vertex - next, next] {
        let edge = super::math::sub(triangle.vertices[other], triangle.vertices[vertex]);
        let square = squared(edge);
        let inverse = inverse_sqrt(load_single(store_single(square)), 3);
        let direction = transform(matrix, edge.map(|v| store_double(mul(load(v), inverse))));
        let threshold = store_double(mul(mul(load(margin), square), inverse));
        let sample = |time| store_double(dot(super::math::sub(point, position(time)), direction));
        if let Some(time) = raster_event(start, selected, threshold, speed, sample(start), sample) {
            selected = time;
        }
    }
    (selected < end).then_some(selected)
}

// A closest edge changes to a face only after crossing its offset sector
// plane. This is a queued query event, not a contact or an impulse.
pub(super) fn face_transition(
    clock: SweepClock,
    surface: &StaticSurface<'_>,
    triangle: &Triangle,
    tracked: &mut TrackedAccess<'_>,
    limit: f64,
    cache_sector: bool,
) -> Option<f64> {
    let super::proximity::Feature::Edge(code) = tracked.as_ref().feature else {
        return None;
    };
    // calc_next_event_BK prepares the plane before invoking the sector
    // solver (0x1002d416–0x1002d49b). Reuse the fixed plane and speed for
    // this prediction, while sampling from the current dispatch time.
    let temporary;
    let sector = if cache_sector && let Some(tracked) = tracked.as_mut() {
        if tracked.face_sector.is_none() {
            let value = prepare_face_sector(clock, surface, triangle, tracked, code, true);
            tracked.face_sector = Some(value);
        }
        tracked.face_sector.as_ref().unwrap()
    } else {
        temporary = prepare_face_sector_readonly(clock, surface, triangle, tracked.as_ref(), code);
        &temporary
    };
    let sector = sector.as_ref()?;
    let anchor = &surface.anchor;
    let sample = |time: f64| {
        let position = anchor.position_at(time);
        let delta =
            std::array::from_fn::<_, 3, _>(|i| sub(load(position[i]), load(sector.plane[i])));
        let normal = sector.normal;
        store_double(add(
            add(
                mul(delta[2], load(normal[2])),
                mul(load(store_double(delta[1])), load(normal[1])),
            ),
            mul(load(store_double(delta[0])), load(normal[0])),
        ))
    };
    let start = clock.time_seconds;
    let end = clock.last_psi_seconds + clock.psi;
    let value = -f64::from(0.01_f32 * 0.1_f32);
    let initial = sample(start);
    if initial <= value {
        return None;
    }
    let selected = raster_event(start, end, value, sector.speed, initial, sample)?;
    let elapsed = selected - start;
    (elapsed > 1e-9 && elapsed <= limit).then_some(elapsed)
}

#[derive(Debug, Default)]
pub(super) struct StaticTriangleGeometry {
    inverse_squares: [OnceLock<f64>; 6],
    directions: [OnceLock<V>; 6],
    sector_normals: [OnceLock<V>; 3],
    face_planes: [OnceLock<[V; 2]>; 3],
}

fn local_geometry(tracked: &mut Tracked) -> &StaticTriangleGeometry {
    tracked.geometry.get_or_insert_with(Arc::default)
}

#[derive(Clone, Debug)]
pub(super) struct FaceSector {
    normal: V,
    plane: V,
    speed: f64,
}

fn prepare_face_sector(
    clock: SweepClock,
    surface: &StaticSurface<'_>,
    triangle: &Triangle,
    tracked: &mut Tracked,
    code: usize,
    cache: bool,
) -> Option<FaceSector> {
    let feature = tracked.feature;
    let event_base = tracked.event_base;
    let geometry = cache.then(|| local_geometry(tracked));
    prepare_face_sector_impl(
        clock, surface, triangle, feature, event_base, code, geometry,
    )
}

fn prepare_face_sector_readonly(
    clock: SweepClock,
    surface: &StaticSurface<'_>,
    triangle: &Triangle,
    tracked: &Tracked,
    code: usize,
) -> Option<FaceSector> {
    prepare_face_sector_impl(
        clock,
        surface,
        triangle,
        tracked.feature,
        tracked.event_base,
        code,
        tracked.geometry.as_deref(),
    )
}

fn prepare_face_sector_impl(
    clock: SweepClock,
    surface: &StaticSurface<'_>,
    triangle: &Triangle,
    feature: super::proximity::Feature,
    event_base: f64,
    code: usize,
    geometry: Option<&StaticTriangleGeometry>,
) -> Option<FaceSector> {
    let mesh = surface.body;
    let sphere = surface.sphere;
    let matrix = surface.basis();
    let anchor = &surface.anchor;
    let query_start = event_base.max(anchor.time);
    let end = clock.last_psi_seconds + clock.psi;
    let local = surface.local_position_at_base(query_start);
    let (first, last) = feature.edge_vertices();
    let first = triangle.vertices[first];
    let edge = super::math::sub(triangle.vertices[last], first);
    let (distance, query_normal) = edge_projection(
        edge,
        super::math::sub(local, first),
        matrix,
        sphere.radius(),
        geometry.map(|g| &g.inverse_squares[code]),
    );
    let [sphere_speed, mesh_speed] = surface.speeds();
    let closure =
        super::polyhedron::projected_speed(sphere, mesh, query_normal, sphere_speed, mesh_speed);
    // update_exact_mindist_events checks reachability before dispatching
    // BK, including its sector events (0x10017a87–0x10017aa4).
    let reachable = add(
        load(super::COLLISION_DISTANCE),
        mul(load(closure), load(end - query_start)),
    );
    if closure < 1e-19 || load_single(distance) >= reachable {
        return None;
    }
    let edge = if code < 3 { code } else { (code + 2) % 3 };
    let [a, b, c] = [
        triangle.vertices[edge],
        triangle.vertices[(edge + 1) % 3],
        triangle.vertices[(edge + 2) % 3],
    ];
    let local_normal = || {
        let direction = super::math::sub(b, a);
        let face = cross_double(direction, super::math::sub(c, a));
        normalized(cross_double(direction, face), 4)
    };
    let normal = transform(
        matrix,
        geometry.map_or_else(local_normal, |g| {
            *g.sector_normals[edge].get_or_init(local_normal)
        }),
    );
    let velocity = anchor.velocity.map(f64::from);
    if store_double(dot(velocity, normal)) >= 0. {
        return None;
    }
    let plane = add_world(surface.origin, transform(matrix, a));
    let speed = f64::from(store_single(square_root(squared(velocity))));
    Some(FaceSector {
        normal,
        plane,
        speed,
    })
}

// p_minimize_Leave_BK uses the infinite edge for the gap and the plane
// passed to update_exact_mindist_events (ivp_mindist_mcases.cxx, 0x10032910).
fn edge_projection(
    edge: V,
    offset: V,
    matrix: M,
    radius: f64,
    cache: Option<&OnceLock<f64>>,
) -> (f32, V) {
    let perpendicular = cross_double(edge, offset);
    let inverse = || store_double(div(load(1.), load(store_double(squared(edge)))));
    let inverse_length_squared = cache.map_or_else(inverse, |slot| *slot.get_or_init(inverse));
    let distance_squared = store_double(mul(squared(perpendicular), load(inverse_length_squared)));
    let lot = transform(matrix, cross_double(edge, perpendicular));
    if let Some(result) =
        rounded_edge_projection(distance_squared, inverse_length_squared, lot, radius)
    {
        return result;
    }
    let inverse_distance = inverse_sqrt(load(distance_squared), 4);
    let factor = -mul(inverse_distance, load(inverse_length_squared));
    let normal = lot.map(|v| f64::from(store_single(mul(load(v), factor))));
    (
        store_single(sub(
            mul(load(distance_squared), inverse_distance),
            load(radius),
        )),
        normal,
    )
}

// Five Newton iterations after the native seed differ from 1/sqrt(d)
// by less than 1e-14 relative in this normal range (see normalized_single).
// Check the binary32 publication of each component, including the gap
// after cancellation against the radius.
pub(super) fn rounded_edge_projection(
    square: f64,
    inverse_edge: f64,
    lot: V,
    radius: f64,
) -> Option<(f32, V)> {
    if !(1e-200..1e200).contains(&square) || !inverse_edge.is_normal() {
        return None;
    }
    let distance = square.sqrt();
    let gap = distance - radius;
    let round = |value: f64, error: f64| {
        let lower = (value - error) as f32;
        let upper = (value + error) as f32;
        (value.is_finite() && lower.to_bits() == upper.to_bits()).then_some(lower)
    };
    let gap = round(gap, (distance + radius.abs()) * 1e-14)?;
    let factor = -inverse_edge / distance;
    if !factor.is_normal() {
        return None;
    }
    let mut normal = [0.; 3];
    for i in 0..3 {
        let value = lot[i] * factor;
        normal[i] = if lot[i] == 0. {
            value
        } else {
            f64::from(round(value, value.abs() * 1e-14 + f64::MIN_POSITIVE)?)
        };
    }
    Some((gap, normal))
}

// Both faces incident to the directed edge have offset sector planes. Sample
// those planes along the hull's motion and recheck the ledge at the crossing.
pub(super) fn moving_hull_face_transition(
    world: &PhysicsWorld,
    sphere: &Body,
    hull: &Body,
    faces: [[V; 3]; 2],
    base: f64,
    limit: f64,
) -> Option<f64> {
    let start = base.max(sphere.motion_time()).max(hull.motion_time());
    let end = world.next_psi_nominal;
    if start >= end {
        return None;
    }
    let a = sphere.collision_speeds();
    let b = hull.collision_speeds();
    let speed = f64::from(a.0) + f64::from(b.0) + (f64::from(a.2) + f64::from(b.2));
    let threshold = -f64::from(0.01_f32 * 0.1_f32);
    let mut best = end;
    for [point, next, previous] in faces {
        let edge = super::math::sub(next, point);
        let face = cross_double(edge, super::math::sub(previous, point));
        let outward = normalized(cross_double(edge, face), 4);
        // calc_next_event_BK uses the same PF evaluator for the edge's two
        // sector planes (0x1002d49b), with each directed endpoint as anchor.
        let sample = |time: f64| {
            let cached = time == start;
            super::polyhedron::point_face_sample(
                sphere.query_pose(time, cached).0,
                hull.query_pose(time, cached),
                point,
                outward,
            )
        };
        if let Some(time) = raster_event(start, best, threshold, speed, sample(start), sample) {
            best = time;
        }
    }
    let elapsed = best - world.clock.time_seconds;
    (best < end && elapsed > 1e-9 && elapsed <= limit).then_some(elapsed)
}

pub(super) fn face_event(
    clock: SweepClock,
    surface: &StaticSurface<'_>,
    triangle: &Triangle,
    mut tracked: Option<&mut TrackedAccess<'_>>,
    limit: f64,
    cache_root: bool,
) -> Option<f64> {
    // next_event_B_POLY dispatches from the retained status (0x1002d577).
    if tracked
        .as_ref()
        .is_some_and(|p| !matches!(p.as_ref().feature, super::proximity::Feature::Face(_)))
    {
        return None;
    }
    // The face solver has the same query anchor throughout the PSI.
    let selected = if cache_root
        && let Some(tracked) = tracked.as_deref_mut().and_then(TrackedAccess::as_mut)
    {
        if let Some(cached) = tracked.static_root {
            cached
        } else {
            let feature = tracked.feature;
            let event_base = tracked.event_base;
            let geometry = local_geometry(tracked);
            let value = face_collision_root(
                clock,
                surface,
                triangle,
                Some((feature, event_base)),
                Some(geometry),
            );
            tracked.static_root = Some(value);
            value
        }
    } else {
        let info = tracked.map(|t| (t.as_ref().feature, t.as_ref().event_base));
        face_collision_root(clock, surface, triangle, info, None)
    }?;
    let elapsed = selected - clock.time_seconds;
    // Preserve the original absolute prediction across input boundaries.
    // update_exact_mindist_events (0x10017870) can replace it with a retry.
    if elapsed > limit {
        return None;
    }
    Some(elapsed)
}

fn face_collision_root(
    clock: SweepClock,
    surface: &StaticSurface<'_>,
    triangle: &Triangle,
    tracked: Option<(super::proximity::Feature, f64)>,
    geometry: Option<&StaticTriangleGeometry>,
) -> Option<f64> {
    let sphere = surface.sphere;
    let anchor = &surface.anchor;
    let entry = tracked.map_or(0, |(feature, _)| {
        let edge = feature.edge();
        if edge < 3 { edge } else { (edge + 2) % 3 }
    });
    let vertices = std::array::from_fn(|i| triangle.vertices[(entry + i) % 3]);
    let face = Triangle {
        vertices,
        feature: triangle.feature,
    };
    let matrix = surface.basis();
    let planes = || physics_planes(&face);
    let [local, sample_plane] =
        geometry.map_or_else(planes, |g| *g.face_planes[entry].get_or_init(planes));
    let point = add_world(surface.origin, transform(matrix, vertices[0]));
    let mut normal = transform(matrix, local);
    let start = tracked.map_or(anchor.time, |(_, event_base)| event_base.max(anchor.time));
    let first = surface.position_at_base(start);
    let radius = sphere.radius();
    let value = radius + super::COLLISION_DISTANCE;
    let initial = store_double(sub(dot(first, normal), dot(point, normal)));
    if initial < 0. {
        normal = normal.map(|v| -v);
    }
    let mut sample_normal = transform(matrix, sample_plane);
    if initial < 0. {
        sample_normal = sample_normal.map(|v| -v);
    }
    let velocity = anchor.velocity.map(f64::from);
    let speed = store_double(dot(velocity, normal));
    if speed >= 0. {
        return None;
    }
    let v0 = store_double(add(
        load_single(store_single(sub(load(initial.abs()), load(radius)))),
        load(radius),
    ));
    let max_speed = -store_double(dot(velocity, normal.map(|v| f64::from(v as f32))));
    if max_speed <= 0. {
        return None;
    }
    let end = clock.last_psi_seconds + clock.psi;
    let duration = end - start;
    if duration <= 0. {
        return None;
    }
    let sample = |time: f64| {
        let position: V = anchor.position_at(time);
        let delta = std::array::from_fn::<_, 3, _>(|i| {
            let difference = sub(load(position[i]), load(point[i]));
            if i == 2 {
                difference
            } else {
                load(store_double(difference))
            }
        });
        store_double(add(
            add(
                mul(delta[2], load(sample_normal[2])),
                mul(delta[1], load(sample_normal[1])),
            ),
            mul(delta[0], load(sample_normal[0])),
        ))
    };
    let selected = if v0 <= value {
        // A neighboring impact can leave a tracked face inside the collision
        // margin while the sphere still moves toward it. Queue the retry from
        // the new trajectory's anchor.
        if !tracked
            .is_some_and(|(feature, _)| matches!(feature, super::proximity::Feature::Face(_)))
        {
            return None;
        }
        start
    } else {
        raster_event(start, end, value, max_speed, v0, &sample)?
    };
    let center = anchor.position_at(selected);
    let local = inverse(matrix, super::math::sub(center, surface.origin));
    // Ball/face schedules the infinite-plane event while the current feature
    // is a face, then recalculates the closest feature at impact.
    let initial_local = inverse(matrix, super::math::sub(first, surface.origin));
    (triangle.contains_projection(initial_local) || triangle.contains_projection(local))
        .then_some(selected)
}

fn add_world(a: V, b: V) -> V {
    super::math::add(a, b)
}

/// A moving face's distance function samples both interpolation trajectories.
/// Freezing the mesh at query time and solving a linear plane crossing loses
/// its rotation, even when that rotation is small.
pub(super) fn moving_face_event(
    world: &PhysicsWorld,
    sphere: &Body,
    mesh: &Body,
    triangle: &Triangle,
    face_base: Option<f64>,
    exact_hull: bool,
    limit: f64,
) -> Option<f64> {
    let anchor = sphere.linear_anchor();
    let start = world
        .tracked_proximity(sphere.id, mesh.id, triangle.feature)
        .map_or(anchor.time, |p| p.event_base.max(anchor.time))
        .max(mesh.motion_time())
        .max(face_base.unwrap_or(anchor.time));
    let tracked_face = face_base.is_some();
    let end = world.clock.last_psi_seconds + world.psi;
    if start >= end {
        return None;
    }
    let solve = || {
        let [plane, sample_plane] = physics_planes(triangle);
        let sample = |time: f64, cached: bool| {
            let face_pose = if cached {
                mesh.object_pose(time)
            } else {
                mesh.pose_at(time)
            };
            let position = anchor.position_at(time);
            super::polyhedron::point_face_sample(
                position,
                face_pose,
                triangle.vertices[0],
                sample_plane,
            )
        };
        let initial = sample(start, true);
        let side = if initial < 0. { -1. } else { 1. };
        let normal =
            transform(mesh.object_pose(start).1, plane).map(|v| f64::from((v * side) as f32));
        let speed = super::polyhedron::projected_speed(
            sphere,
            mesh,
            normal,
            sphere.collision_speeds(),
            mesh.collision_speeds(),
        );
        let radius = sphere.radius();
        let initial = f64::from(store_single(sub(load(initial.abs()), load(radius)))) + radius;
        let threshold = radius + super::COLLISION_DISTANCE;
        let sample = |time| sample(time, false) * side;
        if tracked_face {
            collision_event(
                start,
                end,
                threshold,
                f64::from(0.001_f32) + 0.5 * radius,
                speed,
                initial,
                &sample,
            )
        } else {
            raster_event(start, end, threshold, speed, initial, sample)
        }
    };
    let selected = if exact_hull && tracked_face {
        world.sphere_face_root(sphere.id, mesh.id, solve)
    } else {
        solve()
    }?;
    let elapsed = selected - world.clock.time_seconds;
    if elapsed > limit || (elapsed <= 0. && !tracked_face) {
        return None;
    }
    // A persistent face query uses its plane until the event recalculates
    // the finite feature. Leave past roots to the queue's retry calculation:
    // another event can run after the root but before its scheduled retry.
    if tracked_face {
        return Some(elapsed);
    }
    let (origin, matrix) = mesh.pose_at(selected);
    let position = anchor.position_at(selected);
    let local = inverse(matrix, super::math::sub(position, origin));
    triangle.contains_projection(local).then_some(elapsed)
}

/// The virtual plane catches crossings that enter and leave the edge's
/// collision cylinder between two raster samples.
pub(super) struct EdgeDistance {
    endpoint: V,
    direction: V,
    plane: V,
    plane_offset: f64,
}

impl EdgeDistance {
    pub(super) fn new(point: V, [a, b]: [V; 2], (origin, matrix): (V, M), threshold: f64) -> Self {
        let direction = normalized(super::math::sub(b, a), 3);
        let offset = super::math::sub(add_world(origin, transform(matrix, a)), point);
        let h = cross_double(offset, transform(matrix, direction));
        Self {
            endpoint: a,
            direction,
            plane: normalized(inverse(matrix, h), 4),
            plane_offset: 0.5 * threshold,
        }
    }

    pub(super) fn sample(&self, point: V, (origin, matrix): (V, M)) -> f64 {
        let endpoint = add_world(origin, transform(matrix, self.endpoint));
        let h = cross_double(
            super::math::sub(endpoint, point),
            transform(matrix, self.direction),
        );
        let distance = store_double(square_root(squared(h)));
        let projected = store_double(add(
            dot(h, transform(matrix, self.plane)),
            load(self.plane_offset),
        ));
        distance.min(projected)
    }
}

pub(super) fn moving_hull_edge_event(
    world: &PhysicsWorld,
    sphere: &Body,
    mesh: &Body,
    vertices: [V; 2],
    event_base: f64,
    limit: f64,
) -> Option<f64> {
    let start = event_base.max(sphere.motion_time()).max(mesh.motion_time());
    let end = world.clock.last_psi_seconds + world.psi;
    if start >= end {
        return None;
    }
    let center = sphere.object_pose(start).0;
    let (origin, matrix) = mesh.object_pose(start);
    let radius = sphere.radius();
    let threshold = radius + super::COLLISION_DISTANCE;
    let edge = EdgeDistance::new(center, vertices, (origin, matrix), threshold);
    let direction = transform(matrix, edge.direction);
    let offset = super::math::sub(add_world(origin, transform(matrix, edge.endpoint)), center);
    let normal = normalized(cross_double(cross_double(offset, direction), direction), 4)
        .map(|axis| f64::from(axis as f32));
    let speed = super::polyhedron::projected_speed(
        sphere,
        mesh,
        normal,
        sphere.collision_speeds(),
        mesh.collision_speeds(),
    );
    let initial = edge.sample(center, (origin, matrix));
    let sample = |time| edge.sample(sphere.pose_at(time).0, mesh.pose_at(time));
    let surface = f64::from(0.001_f32) + f64::from(0.9_f32) * radius;
    let selected = collision_event(start, end, threshold, surface, speed, initial, &sample)?;
    let elapsed = selected - world.clock.time_seconds;
    (elapsed <= limit).then_some(elapsed)
}

// IVP_Mindist_Event_Solver::calc_next_event_BP (ivp_mindist_event.cxx,
// 0x1002c260) predicts impact and entry into each incident edge sector.
pub(super) fn moving_hull_point_event(
    world: &PhysicsWorld,
    sphere: &Body,
    mesh: &Body,
    topology: super::poly_query::TopologyView<'_>,
    edge: usize,
    start: f64,
    limit: f64,
) -> Option<(f64, bool)> {
    let end = world.next_psi_nominal;
    if start >= end {
        return None;
    }
    let [vertex, _] = topology.edge_vertices(edge);
    let (origin, matrix) = mesh.query_pose(start, false);
    let center = sphere.query_pose(start, false).0;
    // p_minimize_BP (0x10032050) obtains the world vertex with 0x10018d10,
    // normalizes the displacement with 0x1000de30 and stores f32.
    let offset = super::math::sub(center, compact_vertex_world(origin, matrix, vertex));
    let square = squared(offset);
    let radius = sphere.radius();
    let (normal, distance) = if square < load(1e-19) {
        (offset.map(|value| f64::from(value as f32)), load(0.))
    } else {
        let inverse = inverse_sqrt(square, 4);
        let normal =
            offset.map(|v| f64::from(store_single(load(store_double(mul(load(v), inverse))))));
        (normal, mul(inverse, square))
    };
    let length = f64::from(store_single(sub(distance, load(radius))));
    let sa = sphere.collision_speeds();
    let sb = mesh.collision_speeds();
    let speed = super::polyhedron::projected_speed(sphere, mesh, normal, sa, sb);
    let target = super::COLLISION_DISTANCE;
    if speed < 1e-19 || load(length) >= add(load(target), mul(load(end - start), load(speed))) {
        return None;
    }
    let worst = add(
        add(load_single(sa.2), load_single(sb.2)),
        add(load_single(sa.0), load_single(sb.0)),
    );
    let direction = normal.map(|value| -value);
    let sample = |time| {
        let center = sphere.pose_at(time).0;
        let (origin, matrix) = mesh.pose_at(time);
        let point = compact_vertex_world(origin, matrix, vertex);
        point_pair_value(center, point, direction)
    };
    let surface = f64::from(0.001_f32);
    let mut selected = collision_event(
        start,
        end,
        target + radius,
        surface + radius * 0.5,
        speed,
        sample(start),
        &sample,
    )
    .filter(|&time| time <= end)
    .map(|time| (time, true));

    let end = selected.map_or(end, |(time, _)| time);
    let max_gap = store_double(add(load(length), mul(worst, load(end - start))));
    let omega = load_single(sb.1);
    let deviation = store_double(add(
        add(
            mul(load(max_gap), omega),
            add(mul(square_root(squared(vertex)), omega), load_single(sb.0)),
        ),
        load_single(sa.0),
    ));
    let margin = -mul(
        mul(load(max_gap), load(max_gap)).min(mul(load(target), load(target))),
        load_single(0.5_f32 / mesh.radius() as f32),
    );
    for incident in topology.point_sector_edges(edge) {
        let [_, end_vertex] = topology.edge_vertices(incident);
        let direction = super::math::sub(end_vertex, vertex);
        let square = squared(direction);
        let inverse = inverse_sqrt(load_single(store_single(square)), 3);
        let direction = direction.map(|v| store_double(mul(load(v), inverse)));
        let threshold = store_double(mul(mul(margin, square), inverse));
        let sample = |time| {
            let center = sphere.pose_at(time).0;
            let (origin, matrix) = mesh.pose_at(time);
            let point = compact_vertex_world(origin, matrix, vertex);
            let direction = matrix.map(|row| store_double(dot(row, direction)));
            store_double(dot(super::math::sub(point, center), direction))
        };
        // 0x1003794c returns an immediate sector event when the first
        // value already crosses the limit.
        let initial = sample(start);
        let limit = selected.map_or(end, |(time, _)| time);
        let time = if initial <= threshold {
            Some(start)
        } else {
            raster_event(start, limit, threshold, deviation, initial, sample)
        };
        if let Some(time) = time {
            selected = Some((time, false));
        }
    }
    let (mut time, collision) = selected?;
    if time - start < f64::from(1e-6_f32) {
        // IVP_Mindist::update_exact_mindist_events, 0x10017870.
        let short = collision && start == world.clock.last_psi_seconds;
        let (factor, epsilon, minimum) = if short {
            (0.1_f32, 1e-7_f32, 1e-5_f32)
        } else {
            (1.0_f32, 1e-4_f32, 1e-3_f32)
        };
        let gap = sub(load(length), load(surface));
        let delay = if gap >= load(1e-12) {
            add(
                div(mul(gap, load_single(factor)), worst),
                mul(load_single(epsilon), load(world.psi)),
            )
        } else {
            mul(load_single(minimum), load(world.psi))
        };
        time = store_double(add(load(start), delay));
        if time >= world.next_psi_nominal {
            return None;
        }
    }
    let elapsed = if queued_time(world, time) == world.clock.time_seconds {
        0.
    } else {
        time - world.clock.time_seconds
    };
    (elapsed >= 0. && elapsed <= limit).then_some((elapsed, collision))
}

pub(super) fn moving_feature_event(
    world: &PhysicsWorld,
    sphere: &Body,
    mesh: &Body,
    triangle: &Triangle,
    limit: f64,
) -> Option<f64> {
    let start = world
        .tracked_proximity(sphere.id, mesh.id, triangle.feature)
        .map_or(sphere.motion_time(), |p| {
            p.event_base.max(sphere.motion_time())
        })
        .max(mesh.motion_time());
    let end = world.clock.last_psi_seconds + world.psi;
    if start >= end {
        return None;
    }

    let center = sphere.object_pose(start).0;
    let (origin, matrix) = mesh.object_pose(start);
    let sphere_speed = sphere.collision_speeds();
    let mesh_speed = mesh.collision_speeds();
    let radius = sphere.radius() + super::COLLISION_DISTANCE;
    let speed = |normal: V| {
        let normal = normal.map(|v| f64::from(v as f32));
        super::polyhedron::projected_speed(sphere, mesh, normal, sphere_speed, mesh_speed)
    };
    let mut best = end;
    for edge in 0..3 {
        let a = triangle.vertices[edge];
        let b = triangle.vertices[(edge + 1) % 3];
        let delta = super::math::sub(b, a);
        let direction = normalized(delta, 3);
        let point = add_world(origin, transform(matrix, a));
        let offset = super::math::sub(point, center);
        let h = cross_double(offset, transform(matrix, direction));
        let start_distance = store_double(square_root(squared(h)));
        let lot = normalized(cross_double(h, transform(matrix, direction)), 4);
        let distance = EdgeDistance::new(center, [a, b], (origin, matrix), radius);
        let sample = |time| distance.sample(sphere.pose_at(time).0, mesh.pose_at(time));
        if start_distance > radius
            && let Some(time) =
                raster_event(start, best, radius, speed(lot), start_distance, sample)
            && time > world.clock.time_seconds
        {
            let (origin, matrix) = mesh.pose_at(time);
            let center = inverse(matrix, super::math::sub(sphere.pose_at(time).0, origin));
            let along = store_double(div(dot(super::math::sub(center, a), delta), squared(delta)));
            if (0.0..=1.0).contains(&along) {
                best = time;
            }
        }

        let normal = normalized(super::math::sub(center, point), 4);
        let sample = |time| {
            let (origin, matrix) = mesh.pose_at(time);
            let point = add_world(origin, transform(matrix, a));
            let offset = super::math::sub(sphere.pose_at(time).0, point);
            let distance = store_double(square_root(squared(offset)));
            let projected = store_double(mul(dot(offset, normal), load_single(1.2_f32)));
            distance.min(projected)
        };
        let distance = store_double(square_root(squared(offset)));
        if distance > radius
            && let Some(time) = raster_event(start, best, radius, speed(normal), distance, sample)
            && time > world.clock.time_seconds
        {
            best = time;
        }
    }
    let elapsed = best - world.clock.time_seconds;
    (best < end && elapsed <= limit).then_some(elapsed)
}

fn squared(v: V) -> E {
    add(
        add(mul(load(v[0]), load(v[0])), mul(load(v[1]), load(v[1]))),
        mul(load(v[2]), load(v[2])),
    )
}
fn normalized(v: V, refinements: usize) -> V {
    let x = inverse_sqrt(squared(v), refinements);
    v.map(|v| store_double(mul(load(v), x)))
}
/// Round the native Newton iteration directly at a binary32 publication.
pub(super) fn normalized_single(v: V, square: E, refinements: usize) -> [f32; 3] {
    let d = store_double(square);
    if (1e-200..1e200).contains(&d) && (3..=4).contains(&refinements) {
        // The high-word seed has scaled error at most 0.1. One Newton
        // iteration maps e to -e²(3+e)/2, so four iterations leave
        // less than 1e-12 relative error, including the PC64 roundings.
        let x = 1. / d.sqrt();
        let result = v.map(|a| a * x);
        if result.iter().zip(v).all(|(&a, component)| {
            let error = a.abs() * 1e-12;
            component == 0.
                || a.is_normal() && ((a - error) as f32).to_bits() == ((a + error) as f32).to_bits()
        }) {
            return result.map(|a| a as f32);
        }
    }
    let inverse = inverse_sqrt(square, refinements);
    v.map(|a| store_single(load(a) * inverse))
}

pub(super) fn inverse_sqrt(square: E, refinements: usize) -> E {
    if let Some(exact) = crate::numerics::reciprocal_sqrt_power_of_four(square) {
        return exact;
    }
    let high = (store_double(square).to_bits() >> 32) as u32;
    let mut x = load(f64::from_bits(
        u64::from(((0x7ff00000 - high) >> 1) + 0x1ff00000) << 32,
    ));
    let half = crate::numerics::half(square);
    x = mul(x, inverse_sqrt_correction(mul(mul(half, x), x)));
    for _ in 0..refinements {
        x = refine_inverse_sqrt(x, half);
    }
    x
}

#[inline]
pub(super) fn refine_inverse_sqrt(x: E, half: E) -> E {
    mul(x, inverse_sqrt_correction(mul(mul(x, x), half)))
}
/// The queue manager replaces sub-microsecond collision predictions with a
/// conservative retry. This is separate from the distance function's root.
pub(super) fn queued_collision(
    clock: SweepClock,
    surface: &StaticSurface<'_>,
    triangle: &Triangle,
    tracked: Option<&Tracked>,
    elapsed: f64,
    limit: f64,
) -> Option<f64> {
    let sphere = surface.sphere;
    let anchor = &surface.anchor;
    let base = tracked.map_or(anchor.time, |p| p.event_base.max(anchor.time));
    let mut selected = clock.time_seconds + elapsed;
    if selected - base < 1e-6_f32 as f64 {
        let center = surface.position_at_base(base);
        let (origin, matrix) = surface.body.query_pose(base, false);
        let local = inverse(matrix, super::math::sub(center, origin));
        let gap =
            (length(super::math::sub(local, triangle.closest(local))) - sphere.radius()) as f32;
        let margin = sub(load_single(gap), load_single(0.001_f32));
        let [a, b] = surface.speeds();
        let speed = add(
            add(load_single(a.0), load_single(b.0)),
            add(load_single(a.2), load_single(b.2)),
        );
        // simulate_time_event requests SMALL_DELAY after a sector change
        // (0x10018214), as does the bulk PSI update. A rejected collision
        // requests BIG_DELAY (0x10018210).
        let short_retry = base == clock.last_psi_seconds
            || tracked.is_some_and(|p| p.event_base == base && p.sector_recheck);
        selected = collision_retry(base, clock.psi, margin, speed, short_retry);
    }
    let now = clock.time_seconds;
    let queued = clock.queued_time(selected);
    // A second mindist can round to the timestamp the first one already
    // reached. Reconstruct its event there and consume each query once.
    let elapsed = if queued == now { 0. } else { selected - now };
    let at = if queued >= now { queued } else { selected };
    (elapsed >= 0. && elapsed <= limit && tracked.is_none_or(|p| p.last_collision != Some(at)))
        .then_some(elapsed)
}

/// Point/edge and point/vertex events use the same raster and secant solver as
/// point/face events. An analytic cylinder root is only a broad-phase bound:
/// the original edge direction is approximately normalized before sampling.
pub(super) fn feature_event(
    clock: SweepClock,
    surface: &StaticSurface<'_>,
    triangle: &Triangle,
    mut tracked: Option<&mut TrackedAccess<'_>>,
    limit: f64,
    cache_roots: bool,
) -> Option<f64> {
    // update_exact_mindist_events (0x10017870) computes predictions when
    // the mindist changes. The time manager can advance across several input
    // frames before delivering them (0x1002ef70).
    let roots = if cache_roots
        && let Some(tracked) = tracked.as_deref_mut().and_then(TrackedAccess::as_mut)
    {
        if let Some(cached) = tracked.collision_roots {
            cached
        } else {
            let info = (tracked.feature, tracked.event_base);
            let geometry = local_geometry(tracked);
            let computed = feature_roots(clock, surface, triangle, Some(info), Some(geometry));
            tracked.collision_roots = Some(computed);
            computed
        }
    } else {
        let info = tracked.map(|t| {
            let r = t.as_ref();
            (r.feature, r.event_base)
        });
        feature_roots(clock, surface, triangle, info, None)
    };
    roots
        .as_slice()
        .iter()
        .filter_map(|root| {
            let elapsed = root.time - clock.time_seconds;
            ((elapsed > 0. || root.retry) && elapsed <= limit).then_some(elapsed)
        })
        .reduce(f64::min)
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct CollisionRoot {
    time: f64,
    retry: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct CollisionRoots {
    roots: [CollisionRoot; 6],
    len: u8,
}

impl CollisionRoots {
    fn push(&mut self, root: CollisionRoot) {
        self.roots[self.len as usize] = root;
        self.len += 1;
    }

    pub(super) fn as_slice(&self) -> &[CollisionRoot] {
        &self.roots[..self.len as usize]
    }
}

fn feature_roots(
    clock: SweepClock,
    surface: &StaticSurface<'_>,
    triangle: &Triangle,
    tracked: Option<(super::proximity::Feature, f64)>,
    geometry: Option<&StaticTriangleGeometry>,
) -> CollisionRoots {
    let sphere = surface.sphere;
    let anchor = &surface.anchor;
    let end = clock.last_psi_seconds + clock.psi;
    let duration = end - anchor.time;
    // A squared f32 speed fits in f64 even at the smallest nonzero
    // magnitude. The old guard only used the norm to check for zero.
    if anchor.velocity == [0.; 3] || duration <= 0. {
        return CollisionRoots::default();
    }
    let &LocalMotion {
        position: p,
        velocity: local_velocity,
    } = surface.local_motion();
    let matrix = surface.basis();
    let position = |time| anchor.position_at(time);
    let velocity = anchor.velocity.map(f64::from);
    let radius = sphere.radius() + super::COLLISION_DISTANCE;
    // A triangle can contribute at most one root per edge and per vertex.
    let mut roots = CollisionRoots::default();
    for edge in 0..3 {
        let a = triangle.vertices[edge];
        let b = triangle.vertices[(edge + 1) % 3];
        let delta = super::math::sub(b, a);
        let length2 = super::math::dot(delta, delta);
        let offset = super::math::sub(p, a);
        let projected = super::math::sub(
            offset,
            scale(delta, super::math::dot(offset, delta) / length2),
        );
        let projected_velocity = super::math::sub(
            local_velocity,
            scale(delta, super::math::dot(local_velocity, delta) / length2),
        );
        if let Some(candidate) =
            super::collision::sphere_toi(projected, projected_velocity, radius, duration)
        {
            let along = super::math::dot(
                super::math::add(offset, scale(local_velocity, candidate)),
                delta,
            ) / length2;
            let directed_edge = |feature: super::proximity::Feature| {
                let (a, b) = feature.edge_vertices();
                (matches!(feature, super::proximity::Feature::Edge(_))
                    && ((a == edge && b == (edge + 1) % 3) || (b == edge && a == (edge + 1) % 3)))
                    .then_some((a, b))
            };
            let active = tracked.and_then(|(feature, _)| directed_edge(feature));
            // The tracked edge's collision event uses the infinite line.
            // The closest-feature walk at impact may then select an endpoint.
            if active.is_some() || (0.0..=1.0).contains(&along) {
                let (start, finish) = active
                    .or_else(|| {
                        tracked
                            .map(|(feature, _)| {
                                feature.advance(
                                    triangle,
                                    super::math::add(p, scale(local_velocity, candidate)),
                                )
                            })
                            .and_then(directed_edge)
                    })
                    .unwrap_or((edge, (edge + 1) % 3));
                let code = super::proximity::Feature::directed(start, finish);
                let a = triangle.vertices[start];
                let b = triangle.vertices[finish];
                let offset = super::math::sub(p, a);
                let edge_direction = super::math::sub(b, a);
                let edge_square = super::math::dot(edge_direction, edge_direction);
                let along_start = super::math::dot(offset, edge_direction) / edge_square;
                let along_speed = super::math::dot(local_velocity, edge_direction) / edge_square;
                // A sector transition rebuilds the edge distance function at
                // the query's event time. Using the preceding PSI instead
                // changes its separating plane and the secant root.
                let mut start =
                    tracked.map_or(anchor.time, |(_, event_base)| event_base.max(anchor.time));
                if active.is_none() {
                    if along_start < 0. && along_speed > 0. {
                        start = start.max(anchor.time - along_start / along_speed);
                    } else if along_start > 1. && along_speed < 0. {
                        start = start.max(anchor.time + (1. - along_start) / along_speed);
                    }
                }
                start = clock.last_psi_seconds + f64::from((start - clock.last_psi_seconds) as f32);
                let point = add_world(surface.origin, transform(matrix, a));
                let unit = || normalized(edge_direction, 3);
                let direction = transform(
                    matrix,
                    geometry.map_or_else(unit, |g| *g.directions[code].get_or_init(unit)),
                );
                let start_position = position(start);
                let cross_at_start =
                    cross_double(super::math::sub(point, start_position), direction);
                let plane = normalized(cross_at_start, 4);
                let plane_offset = 0.5 * radius;
                let distance = |h| {
                    let distance = store_double(square_root(squared(h)));
                    distance.min(store_double(add(dot(h, plane), load(plane_offset))))
                };
                let sample = |time| {
                    distance(cross_double(
                        super::math::sub(point, position(time)),
                        direction,
                    ))
                };
                let local = inverse(matrix, super::math::sub(start_position, surface.origin));
                let offset = super::math::sub(local, a);
                // BK's projected-speed bound comes from its two cross
                // products, not an analytically projected segment distance.
                // Keeping the directed edge and the double stores matters
                // when two ledges share the same geometric segment.
                let (_, normal) = edge_projection(
                    edge_direction,
                    offset,
                    matrix,
                    0.,
                    geometry.map(|g| &g.inverse_squares[code]),
                );
                let initial = distance(cross_at_start);
                let time = if active.is_some() && initial <= radius {
                    // calc_next_event_BK calls the same collision bracket
                    // as BP with the edge-specific surface at 0x1002d281.
                    let [a, b] = surface.speeds();
                    let speed =
                        super::polyhedron::projected_speed(sphere, surface.body, normal, a, b);
                    collision_event(
                        start,
                        end,
                        radius,
                        f64::from(0.001_f32) + f64::from(0.9_f32) * sphere.radius(),
                        speed,
                        initial,
                        &sample,
                    )
                } else {
                    let projected_speed = -store_double(dot(velocity, normal));
                    raster_event(start, end, radius, projected_speed, initial, sample)
                };
                if let Some(time) = time {
                    let local = inverse(matrix, super::math::sub(position(time), surface.origin));
                    let along =
                        super::math::dot(super::math::sub(local, a), edge_direction) / edge_square;
                    if active.is_some() || (0.0..=1.0).contains(&along) {
                        let retry = active.is_some() && time - start < f64::from(1e-6_f32);
                        roots.push(CollisionRoot { time, retry });
                    }
                }
            }
        }
        if super::collision::sphere_toi(offset, local_velocity, radius, duration).is_some() {
            let point = add_world(surface.origin, transform(matrix, a));
            // A rechecked edge can become a vertex partway through the PSI.
            // Its new raster starts at that query's time.
            let active = tracked.filter(|(feature, _)| {
                matches!(feature, super::proximity::Feature::Vertex(i) if i % 3 == edge)
            });
            let start = active.map_or(anchor.time, |(_, event_base)| event_base.max(anchor.time));
            let sample = |time| {
                store_double(square_root(squared(super::math::sub(
                    point,
                    position(time),
                ))))
            };
            let start_position = position(start);
            let difference = super::math::sub(start_position, point);
            let normal = normalized(difference, 4).map(|v| f64::from(v as f32));
            let initial = store_double(square_root(squared(difference)));
            let inside = active.is_some() && initial <= radius;
            let time = if inside {
                // calc_next_event_BP (0x1002c409) uses the collision bracket
                // for a retained vertex already inside the collision margin.
                // An immediate result is delayed by queued_collision.
                let direction = normal.map(|v| -v);
                let sample = |time| point_pair_value(position(time), point, direction);
                let [a, b] = surface.speeds();
                let speed = super::polyhedron::projected_speed(sphere, surface.body, normal, a, b);
                collision_event(
                    start,
                    end,
                    radius,
                    f64::from(0.001_f32) + sphere.radius() * 0.5,
                    speed,
                    point_pair_value(start_position, point, direction),
                    &sample,
                )
            } else {
                let projected_speed = -store_double(dot(velocity, normal));
                raster_event(start, end, radius, projected_speed, initial, sample)
            };
            if let Some(time) = time {
                // The queue can delay a sub-microsecond root beyond the
                // current input frame. Keep it until queued_collision has
                // applied the delay relative to the original query time.
                let retry = active.is_some() && time - start < f64::from(1e-6_f32);
                roots.push(CollisionRoot { time, retry });
            }
        }
    }
    roots
}

/// A query already within the collision margin steps forward until it
/// separates or approaches again. An immediate result is queued for retry.
pub(super) fn collision_event(
    start: f64,
    end: f64,
    value: f64,
    surface: f64,
    speed: f64,
    initial: f64,
    sample: &impl Fn(f64) -> f64,
) -> Option<f64> {
    collision_event_sampled(
        start,
        end,
        value,
        surface,
        speed,
        load(initial),
        &|time, _| load(sample(time)),
    )
}

pub(super) fn collision_event_sampled(
    start: f64,
    end: f64,
    value: f64,
    surface: f64,
    speed: f64,
    initial: E,
    sample: &dyn Fn(f64, Option<usize>) -> E,
) -> Option<f64> {
    if speed <= 0. {
        return None;
    }

    // The collision branch and the ordinary bracket use an f64 reciprocal
    // (0x10037ba6–0x10037bbf, 0x10037992).
    let inverse = load(crate::numerics::div_to_double(1., speed));
    let value_wide = load(value);
    if initial > value_wide {
        return raster_search(
            (start, store_double(initial), 0),
            end,
            value,
            inverse,
            sample,
        );
    }

    let mut t0 = start;
    let initial_limit = crate::numerics::spill_double(initial);
    let mut v0 = initial;
    let mut index = 0;
    let surface = load(surface);
    let end_wide = load(end);
    while t0 < end {
        let step = mul(sub(v0, surface), inverse);
        let remaining = sub(load(t0), end_wide);
        let step = if add(remaining, step) > load(0.) {
            add(-remaining, load(1e-8))
        } else {
            step.max(load(0.))
        };
        let (t1, ticks) = raster_time(t0, step);
        index += ticks;
        // 0x10037cb4–0x10037cf1 keeps the sample in x87 while still
        // inside the margin, storing it only on entry to the bracket.
        let v1 = sample(t1, Some(index));
        if v1 > value_wide {
            return if t1 > end {
                None
            } else {
                raster_search((t1, store_double(v1), index), end, value, inverse, sample)
            };
        }
        if v1 <= initial_limit {
            return Some(t0);
        }
        if t1 == t0 {
            return None;
        }
        t0 = t1;
        v0 = v1;
    }
    None
}

#[inline]
fn inverse_deviation(speed: E) -> E {
    crate::numerics::spill_double(div(load(1.), speed))
}

fn raster_time(time: f64, step: E) -> (f64, usize) {
    // The imported __ftol receives the PC64 product directly (0x100379dd).
    // `ticks` is a small integer (<= 20) and `1.0_f32 / 200.` has 24-bit mantissa,
    // so their binary64 product is exact in PC64.
    let ticks = mul(step, load(200.)).trunc_to_i32().max(1);
    let delta = f64::from(ticks) * f64::from(1.0_f32 / 200.);
    (crate::numerics::add_to_double(time, delta), ticks as usize)
}

pub(super) fn raster_event(
    start: f64,
    end: f64,
    value: f64,
    max_speed: f64,
    initial: f64,
    sample: impl Fn(f64) -> f64,
) -> Option<f64> {
    raster_event_sampled(
        start,
        end,
        value,
        load(max_speed),
        load(initial),
        &|time, _| load(sample(time)),
    )
}

pub(super) fn raster_event_sampled(
    start: f64,
    end: f64,
    value: f64,
    max_speed: E,
    initial: E,
    sample: &dyn Fn(f64, Option<usize>) -> E,
) -> Option<f64> {
    if max_speed <= load(0.) || initial <= load(value) {
        return None;
    }
    raster_search(
        (start, store_double(initial), 0),
        end,
        value,
        inverse_deviation(max_speed),
        sample,
    )
}

#[inline(never)]
fn raster_search(
    (mut t0, mut v0, mut index): (f64, f64, usize),
    end: f64,
    value: f64,
    inverse: E,
    sample: &dyn Fn(f64, Option<usize>) -> E,
) -> Option<f64> {
    const MAX_TICKS: usize = 20;
    let target = load(value);
    let end_wide = load(end);
    for _ in 0..MAX_TICKS {
        let safe = mul(sub(load(v0), target), inverse);
        let remaining = sub(load(t0), end_wide);
        if add(remaining, safe) > load(0.) {
            return None;
        }

        // Physics_RT keeps the full time difference for the first test, but
        // reloads its f32 copy for the doubled-step test (0x10037999–0x100379d7).
        let step = add(safe, safe);
        let step = if add(crate::numerics::spill_single(remaining), step) > load(0.) {
            add(sub(end_wide, load(t0)), load(1e-8))
        } else {
            step
        };
        let (t1, ticks) = raster_time(t0, step);
        index += ticks;
        let v1 = sample(t1, Some(index));
        if v1 <= target {
            let root = refine_root((t0, v0), (t1, store_double(v1)), target, sample);
            return (root <= end).then_some(root);
        }
        if index == MAX_TICKS || t1 >= end || t1 == t0 {
            return None;
        }
        t0 = t1;
        v0 = store_double(v1);
    }
    None
}

fn refine_root(
    (mut left, mut low): (f64, f64),
    (mut right, mut high): (f64, f64),
    value: E,
    sample: &dyn Fn(f64, Option<usize>) -> E,
) -> f64 {
    // calc_nullstelle (0x10037790) uses fresh poses and compares the
    // returned x87 sample before storing the endpoint for the next secant.
    for count in 0..68 {
        let t0 = load(left);
        let t1 = load(right);
        let low_wide = load(low);
        let interpolated = add(
            div(
                mul(sub(t1, t0), sub(value, low_wide)),
                sub(load(high), low_wide),
            ),
            t0,
        );
        let mut trial = store_double(interpolated);
        if count & 3 == 3 {
            let time = load(trial);
            trial = store_double(add(
                mul(add(sub(t0, time), sub(t1, time)), load(0.375)),
                time,
            ));
        }

        let observed = sample(trial, None);
        if sub(observed, value).abs() < load(1e-8) {
            return trial;
        }
        if observed >= value {
            left = trial;
            low = store_double(observed);
        } else {
            right = trial;
            high = store_double(observed);
        }
    }
    left
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        BodyParameters,
        world::{BodyDefinition, Material, Shape, WorldConfig, collision::CollisionMesh},
    };
    use std::sync::Arc;

    #[test]
    fn raster_step_reloads_the_single_precision_time_for_the_second_limit_check() {
        let trial = Cell::new(None);
        let event = raster_event_sampled(
            0.,
            0.01,
            0.,
            load(1.),
            load(0.00499999995),
            &|time, index| {
                assert_eq!(trial.replace(Some((time.to_bits(), index))), None);
                load(1.)
            },
        );
        // Physics_RT 0x10037987–0x10037a0a advances two ticks. Checking
        // the doubled step against an f64 limit would advance only one.
        assert_eq!(trial.get(), Some((0x3f84_7ae1_4000_0000, Some(2))));
        assert_eq!(event, None);
    }

    #[test]
    fn secant_tolerance_compares_the_sample_before_its_f64_store() {
        let rounded = 1. + 1e-8;
        let observed = add(load(rounded), load(2.0_f64.powi(-53)));
        let calls = Cell::new(0);
        let root = refine_root((0., 2.), (1., 0.), load(1.), &|time, index| {
            assert_eq!(index, None);
            let count = calls.get();
            calls.set(count + 1);
            if count == 0 {
                assert_eq!(time, 0.5);
                observed
            } else {
                load(1.)
            }
        });
        // The DLL continues at 0x1003787c. A prior f64 write would pass
        // the tolerance test and return the first secant instead.
        assert_eq!(store_double(observed), rounded);
        assert_eq!(calls.get(), 2);
        assert!(root > 0.5);
    }

    #[test]
    fn edge_to_face_query_crosses_the_offset_sector_before_contact() {
        let triangle = Triangle {
            vertices: [[0., 0., 0.], [2., 0., 0.], [0., 0., 2.]],
            feature: 0,
        };
        let mut world = PhysicsWorld::new(WorldConfig {
            gravity: [0.; 3],
            ..Default::default()
        })
        .unwrap();
        world
            .insert(BodyDefinition {
                id: 1,
                body: BodyParameters::default(),
                shape: Shape::TriangleMesh(Arc::new(
                    CollisionMesh::new(&triangle.vertices, &[[0, 1, 2]]).unwrap(),
                )),
                material: Material {
                    friction: 0.,
                    elasticity: 0.,
                },
                fixed: true,
                frozen: false,
                collision_enabled: true,
                group: String::new(),
            })
            .unwrap();
        world
            .insert(BodyDefinition {
                id: 2,
                body: BodyParameters {
                    position: [1., 0.3, -0.1],
                    velocity: [0., -10., 20.],
                    ..Default::default()
                },
                shape: Shape::Sphere(0.2),
                material: Material {
                    friction: 0.,
                    elasticity: 0.,
                },
                fixed: false,
                frozen: false,
                collision_enabled: true,
                group: String::new(),
            })
            .unwrap();
        world
            .sphere_queries
            .entry_or_default((2, 1))
            .tracked
            .insert(
                0,
                Tracked {
                    feature: super::super::proximity::Feature::Edge(0),
                    serial: 0,
                    event_base: 0.,
                    sector_recheck: false,
                    last_collision: None,
                    collision_roots: Default::default(),
                    static_root: Default::default(),
                    face_sector: Default::default(),
                    geometry: Default::default(),
                },
            );
        let compare = |world: &mut PhysicsWorld| {
            let clock = SweepClock::from_world(world);
            let psi = world.psi;
            let (bodies, queries) = (&world.bodies, &mut world.sphere_queries);
            let mesh = bodies.get(&1).unwrap();
            let sphere = bodies.get(&2).unwrap();
            let surface = StaticSurface::new(mesh, sphere, mesh.origin());
            let tracked = queries
                .get_mut(&(sphere.id, mesh.id))
                .unwrap()
                .tracked
                .get_mut(&triangle.feature)
                .unwrap();
            let mut access = TrackedAccess::Mut(tracked);
            let uncached =
                face_transition(clock, &surface, &triangle, &mut access, psi, false).unwrap();
            let cached =
                face_transition(clock, &surface, &triangle, &mut access, psi, true).unwrap();
            assert_eq!(cached.to_bits(), uncached.to_bits());
            cached
        };
        let crossing = compare(&mut world);
        assert!((crossing - (0.1 + f64::from(0.01_f32 * 0.1_f32)) / 20.).abs() < 1e-8);
        assert!(crossing < (0.3 - 0.2 - super::super::COLLISION_DISTANCE) / 10.);
        world.clock.time_seconds = 0.5 * crossing;
        assert!(compare(&mut world) < crossing);
        world.recheck_sphere_triangle(
            super::super::ContactKey {
                a: 1,
                b: 2,
                feature: 0,
                region: super::super::ContactRegion::Face,
            },
            true,
        );
        assert!(
            world
                .tracked_proximity(2, 1, 0)
                .unwrap()
                .face_sector
                .is_none()
        );
        world
            .sphere_queries
            .get_mut(&(2, 1))
            .unwrap()
            .tracked
            .get_mut(&0)
            .unwrap()
            .feature = super::super::proximity::Feature::Face(0);
        let face_time = |world: &mut PhysicsWorld, limit, cache_root| {
            let clock = SweepClock::from_world(world);
            let (bodies, queries) = (&world.bodies, &mut world.sphere_queries);
            let mesh = bodies.get(&1).unwrap();
            let sphere = bodies.get(&2).unwrap();
            let surface = StaticSurface::new(mesh, sphere, mesh.origin());
            let mut access = queries
                .get_mut(&(2, 1))
                .and_then(|q| q.tracked.get_mut(&0))
                .map(TrackedAccess::Mut);
            face_event(
                clock,
                &surface,
                &triangle,
                access.as_mut(),
                limit,
                cache_root,
            )
        };
        assert!(face_time(&mut world, 0., true).is_none());
        world.clock.time_seconds += 0.001;
        let psi = world.psi;
        let direct = face_time(&mut world, psi, false).unwrap();
        let cached = face_time(&mut world, psi, true).unwrap();
        assert_eq!(cached.to_bits(), direct.to_bits());
        assert!(world.collisions.is_empty());
    }

    #[test]
    fn reversed_half_edge_keeps_the_same_segment_collision() {
        let triangle = Triangle {
            vertices: [[0., 0., -2.], [0., 0., 2.], [0., -3., 0.]],
            feature: 0,
        };
        let mut world = PhysicsWorld::new(WorldConfig {
            gravity: [0.; 3],
            ..Default::default()
        })
        .unwrap();
        world
            .insert(BodyDefinition {
                id: 1,
                body: BodyParameters::default(),
                shape: Shape::TriangleMesh(Arc::new(
                    CollisionMesh::new(&triangle.vertices, &[[0, 1, 2]]).unwrap(),
                )),
                material: Material {
                    friction: 0.,
                    elasticity: 0.,
                },
                fixed: true,
                frozen: false,
                collision_enabled: true,
                group: String::new(),
            })
            .unwrap();
        world
            .insert(BodyDefinition {
                id: 2,
                body: BodyParameters {
                    position: [0.8, 0.8, 0.],
                    velocity: [-30., -30., 0.],
                    ..Default::default()
                },
                shape: Shape::Sphere(0.5),
                material: Material {
                    friction: 0.,
                    elasticity: 0.,
                },
                fixed: false,
                frozen: false,
                collision_enabled: true,
                group: String::new(),
            })
            .unwrap();
        let mut times = Vec::new();
        // The sphere approaches the middle of edge 0 from outside the face.
        // Reversing its directed half-edge must not reject that same segment.
        for edge in [0, 4] {
            world
                .sphere_queries
                .entry_or_default((2, 1))
                .tracked
                .insert(
                    0,
                    super::super::proximity::Tracked {
                        feature: super::super::proximity::Feature::Edge(edge),
                        serial: 0,
                        event_base: 0.,
                        sector_recheck: false,
                        last_collision: None,
                        collision_roots: Default::default(),
                        static_root: Default::default(),
                        face_sector: Default::default(),
                        geometry: Default::default(),
                    },
                );
            let clock = SweepClock::from_world(&world);
            let psi = world.psi;
            let (bodies, queries) = (&world.bodies, &mut world.sphere_queries);
            let mesh = bodies.get(&1).unwrap();
            let surface = StaticSurface::new(mesh, bodies.get(&2).unwrap(), mesh.origin());
            let mut access = queries
                .get_mut(&(2, 1))
                .and_then(|q| q.tracked.get_mut(&0))
                .map(TrackedAccess::Mut);
            assert!(feature_event(clock, &surface, &triangle, access.as_mut(), 0., true).is_none());
            let time = feature_event(clock, &surface, &triangle, access.as_mut(), psi, true)
                .expect("collision with the middle of the edge");
            let uncached = feature_event(clock, &surface, &triangle, access.as_mut(), psi, false);
            assert_eq!(uncached.map(f64::to_bits), Some(time.to_bits()));
            times.push(time);
        }
        let expected = (0.8 - (0.5 + super::super::COLLISION_DISTANCE) / 2_f64.sqrt()) / 30.;
        assert!((times[0] - expected).abs() < 1e-8, "{times:?}");
        assert!((times[0] - times[1]).abs() < 1e-12, "{times:?}");
    }
}
