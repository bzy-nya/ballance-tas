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
    swept_aabb: Cell<Option<(u64, V, V)>>,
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
            swept_aabb: Cell::new(None),
        }
    }

    #[inline]
    fn swept_aabb(&self, duration: f64, radius: f64) -> (V, V) {
        let key = duration.to_bits();
        if let Some((cached, s_min, s_max)) = self.swept_aabb.get()
            && cached == key
        {
            return (s_min, s_max);
        }
        let &LocalMotion {
            position: p,
            velocity: local_velocity,
        } = self.local_motion();
        let p_end = super::math::add(p, scale(local_velocity, duration));
        let mut s_min = [0.0; 3];
        let mut s_max = [0.0; 3];
        for k in 0..3 {
            let expand = radius + (p[k].abs() + p_end[k].abs()) * 1e-9 + 1e-6;
            s_min[k] = p[k].min(p_end[k]) - expand;
            s_max[k] = p[k].max(p_end[k]) + expand;
        }
        self.swept_aabb.set(Some((key, s_min, s_max)));
        (s_min, s_max)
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
    let (sector, _) = vertex_prediction(clock, surface, triangle, tracked, cache_root);
    sector_elapsed(clock, tracked.as_ref(), sector?, limit)
}

// The two solvers in calc_next_event_BP update a single event (0x1002c61e).
// Compare the roots before applying the manager's retry delay. Otherwise
// a discarded hit can overtake the delayed sector entry on the same query.
fn vertex_prediction(
    clock: SweepClock,
    surface: &StaticSurface<'_>,
    triangle: &Triangle,
    tracked: &mut TrackedAccess<'_>,
    cache: bool,
) -> (Option<f64>, CollisionRoots) {
    let query = tracked.as_ref();
    if cache && let (Some(sector), Some(hits)) = (query.static_root, query.collision_roots) {
        return (sector, hits);
    }
    let mut hits = feature_roots(
        clock,
        surface,
        triangle,
        Some((query.feature, query.event_base)),
        GeometrySlot::Read(None),
    );
    let sector = vertex_sector_root(clock, surface, triangle, query, &mut hits);
    if cache && let Some(query) = tracked.as_mut() {
        query.static_root = Some(sector);
        query.collision_roots = Some(hits);
    }
    (sector, hits)
}

fn sector_elapsed(clock: SweepClock, tracked: &Tracked, selected: f64, limit: f64) -> Option<f64> {
    let now = clock.time_seconds;
    // The time manager delivers each min-list entry at its f32 queue key,
    // including other queries queued at the timestamp just processed.
    // A query already rechecked at that timestamp must use its new schedule.
    let same_queue_time = clock.queued_time(selected) == now && tracked.event_base < now;
    let elapsed = if same_queue_time { 0. } else { selected - now };
    // A sibling edge can be just one queue unit later, even when
    // the absolute difference is below one nanosecond.
    (elapsed <= limit && (same_queue_time || clock.queued_time(selected) > now && elapsed > 0.))
        .then_some(elapsed)
}

fn vertex_sector_root(
    clock: SweepClock,
    surface: &StaticSurface<'_>,
    triangle: &Triangle,
    tracked: &Tracked,
    hits: &mut CollisionRoots,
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
    let radius = sphere.radius();
    let dt = end - start;
    let velocity = anchor.velocity.map(f64::from);

    // Fast certified hardware f64 reachability & f32 distance check, avoiding
    // software square_root + 3x Extended::div for unreachable or certified vertices.
    let mut certified_distance: Option<f32> = None;
    let sq_f64 = (offset[0] * offset[0] + offset[1] * offset[1]) + offset[2] * offset[2];
    if sq_f64 > 1e-200 && sq_f64 < 1e200 && dt.is_finite() {
        let len_f64 = sq_f64.sqrt();
        let max_closing =
            (velocity[0].abs() + velocity[1].abs() + velocity[2].abs()) * 1.0001;
        let quick_margin =
            (len_f64 + radius.abs() + max_closing * dt.abs()) * 1e-6 + 1e-6;
        if len_f64 - radius
            > super::COLLISION_DISTANCE + max_closing * dt.max(0.0) + quick_margin
        {
            return None;
        }
        let gap_err = (len_f64 + radius.abs()) * (32. * f64::EPSILON) + 1e-100;
        if let Some(dist_f32) = crate::numerics::certify_single(len_f64 - radius, gap_err) {
            let inv_len = 1.0 / len_f64;
            let mut norm = [0.0; 3];
            let mut norm_ok = true;
            for i in 0..3 {
                if offset[i] == 0.0 {
                    norm[i] = offset[i];
                } else {
                    let c = offset[i] * inv_len;
                    let err = c.abs() * (32. * f64::EPSILON) + 1e-100;
                    if let Some(v) = crate::numerics::certify_single(c, err) {
                        norm[i] = f64::from(v);
                    } else {
                        norm_ok = false;
                        break;
                    }
                }
            }
            if norm_ok {
                let p2 = velocity[2] * norm[2];
                let p1 = velocity[1] * norm[1];
                let p0 = velocity[0] * norm[0];
                let closing_f64 = (p2 + p1) + p0;
                let closing_mag = p2.abs() + p1.abs() + p0.abs();
                let reach_f64 = super::COLLISION_DISTANCE + closing_f64 * dt;
                let reach_err = (super::COLLISION_DISTANCE + closing_mag * dt.abs())
                    * (32. * f64::EPSILON)
                    + 1e-100;
                if reach_f64.is_finite() && reach_err.is_finite() {
                    let dist_f64 = f64::from(dist_f32);
                    if dist_f64 > reach_f64 + reach_err {
                        return None;
                    }
                    if dist_f64 <= reach_f64 - reach_err {
                        certified_distance = Some(dist_f32);
                    }
                }
            }
        }
    }

    let distance = match certified_distance {
        Some(d) => d,
        None => {
            let length = square_root(squared(offset));
            if length <= load(0.) {
                return None;
            }
            let distance = store_single(sub(length, load(radius)));
            let normal = offset.map(|v| f64::from(store_single(div(load(v), length))));
            let closing = dot(velocity, normal);
            // The event manager first checks whether the current separation can
            // reach collision distance during this PSI. This also gates sector events.
            let reachable = add(
                load(super::COLLISION_DISTANCE),
                mul(closing, load(dt)),
            );
            if load_single(distance) > reachable {
                return None;
            }
            distance
        }
    };
    let max_distance = f64::from(distance) + speed * dt;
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
        let sample = |time| {
            let d = super::math::sub(point, position(time));
            crate::numerics::dot3_to_double(
                [d[2], d[1], d[0]],
                [direction[2], direction[1], direction[0]],
            )
            .unwrap_or_else(|| store_double(dot(d, direction)))
        };
        if let Some(time) = raster_event(start, selected, threshold, speed, sample(start), sample) {
            selected = time;
        }
    }
    // A near-immediate sector entry wins before the retry delay.
    // Keep normal predictions separate for the time manager, which
    // can recheck a rejected impact without reaching its next sector.
    if selected < end && selected - start < f64::from(1e-6_f32) {
        if !hits.is_empty() && hits.times[0] <= selected {
            return None;
        }
        *hits = CollisionRoots::default();
        let margin = sub(load_single(distance), load_single(0.001_f32));
        selected = collision_retry(start, clock.psi, margin, load(speed), false);
    }
    (selected < end).then_some(selected)
}

#[inline]
fn plane_sample_certified(position: V, plane: V, normal: V) -> f64 {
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
        return unsafe { plane_sample_certified_v3(position, plane, normal) };
    }
    plane_sample_certified_impl::<false>(position, plane, normal)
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
unsafe fn plane_sample_certified_v3(position: V, plane: V, normal: V) -> f64 {
    plane_sample_certified_impl::<true>(position, plane, normal)
}

#[inline(always)]
fn plane_sample_certified_impl<const HW_FMA: bool>(position: V, plane: V, normal: V) -> f64 {
    use crate::numerics::{
        certify_double_sum, safe_f64_for_mul, sub_to_double, two_prod_err_opt, two_sum,
    };

    let d0 = sub_to_double(position[0], plane[0]);
    let d1 = sub_to_double(position[1], plane[1]);
    if position[2].is_finite()
        && plane[2].is_finite()
        && safe_f64_for_mul(d0)
        && safe_f64_for_mul(d1)
        && safe_f64_for_mul(normal[0])
        && safe_f64_for_mul(normal[1])
        && safe_f64_for_mul(normal[2])
    {
        let (d2, ed2) = two_sum(position[2], -plane[2]);
        if safe_f64_for_mul(d2) {
            let p2 = d2 * normal[2];
            let p1 = d1 * normal[1];
            let p0 = d0 * normal[0];
            let e2 = two_prod_err_opt::<HW_FMA>(d2, normal[2], p2) + ed2 * normal[2];
            let e1 = two_prod_err_opt::<HW_FMA>(d1, normal[1], p1);
            let e0 = two_prod_err_opt::<HW_FMA>(d0, normal[0], p0);
            let (s21, t21) = two_sum(p2, p1);
            let (sum, t0) = two_sum(s21, p0);
            let tail = (t21 + t0) + ((e2 + e1) + e0);
            let uncertainty = (p2.abs() + p1.abs() + p0.abs() + s21.abs() + sum.abs())
                * 2.0_f64.powi(-60)
                + ed2.abs() * normal[2].abs() * 2.0_f64.powi(-51);
            if let Some(certified) = certify_double_sum(sum, tail, uncertainty) {
                return certified;
            }
        }
    }
    let delta2 = sub(load(position[2]), load(plane[2]));
    store_double(add(
        add(mul(delta2, load(normal[2])), mul(load(d1), load(normal[1]))),
        mul(load(d0), load(normal[0])),
    ))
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
    // this prediction. As for BP, do not move the query start when another
    // triangle dispatches a crossing at the same f32 queue key.
    let start = tracked.as_ref().event_base.max(surface.anchor.time);
    let temporary;
    let sector = if cache_sector {
        if tracked.as_ref().face_sector.is_some() {
            tracked.as_ref().face_sector.as_ref().unwrap()
        } else if let Some(tracked) = tracked.as_mut() {
            let value = prepare_face_sector(clock, surface, triangle, tracked, code, true);
            tracked.face_sector = Some(value);
            tracked.face_sector.as_ref().unwrap()
        } else {
            temporary =
                prepare_face_sector_readonly(clock, surface, triangle, tracked.as_ref(), code);
            &temporary
        }
    } else {
        temporary = prepare_face_sector_readonly(clock, surface, triangle, tracked.as_ref(), code);
        &temporary
    };
    let sector = sector.as_ref()?;
    let anchor = &surface.anchor;
    let sample = |time: f64| plane_sample_certified(anchor.position_at(time), sector.plane, sector.normal);
    let end = clock.last_psi_seconds + clock.psi;
    let value = -f64::from(0.01_f32 * 0.1_f32);
    let initial = sample(start);
    if initial <= value {
        return None;
    }
    let selected = raster_event(start, end, value, sector.speed, initial, sample)?;
    sector_elapsed(clock, tracked.as_ref(), selected, limit)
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

enum GeometrySlot<'a> {
    Read(Option<&'a StaticTriangleGeometry>),
    Mut(&'a mut Option<Arc<StaticTriangleGeometry>>),
}

impl<'a> GeometrySlot<'a> {
    #[inline]
    fn existing(&self) -> Option<&StaticTriangleGeometry> {
        match self {
            Self::Read(g) => *g,
            Self::Mut(g) => g.as_deref(),
        }
    }

    #[inline]
    fn get_or_alloc(&mut self) -> Option<&StaticTriangleGeometry> {
        match self {
            Self::Read(g) => *g,
            Self::Mut(g) => Some(g.get_or_insert_with(Arc::default)),
        }
    }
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
    let geometry = if cache {
        GeometrySlot::Mut(&mut tracked.geometry)
    } else {
        GeometrySlot::Read(tracked.geometry.as_deref())
    };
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
        GeometrySlot::Read(tracked.geometry.as_deref()),
    )
}

fn prepare_face_sector_impl(
    clock: SweepClock,
    surface: &StaticSurface<'_>,
    triangle: &Triangle,
    feature: super::proximity::Feature,
    event_base: f64,
    code: usize,
    geometry: GeometrySlot<'_>,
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
    let offset = super::math::sub(local, first);
    let [sphere_speed, mesh_speed] = surface.speeds();
    let dt = end - query_start;
    // Fast unreachable / moving-away reject before computing edge_projection and projected_speed.
    if dt.is_finite() {
        let e_sq = super::math::dot(edge, edge);
        let p = super::math::cross(edge, offset);
        let p_sq = super::math::dot(p, p);
        if e_sq > 1e-200 && p_sq.is_finite() {
            let dist_line = (p_sq / e_sq).sqrt();
            let dist_approx = dist_line - sphere.radius();
            let va = sphere.velocity.map(f64::from);
            let vb = mesh.velocity.map(f64::from);
            let v_mag = (va[0] - vb[0]).abs() + (va[1] - vb[1]).abs() + (va[2] - vb[2]).abs();
            // When body b is stationary and neither body has rotational surface speed,
            // closure = -dot(local_vel, offset_perp) / dist_line.
            let static_sphere = mesh.velocity == [0.; 3]
                && sphere_speed.2 == 0.0
                && mesh_speed.2 == 0.0
                && sphere.velocity == anchor.velocity
                && (sphere_speed.3[0] * sphere_speed.3[0]
                    + sphere_speed.3[1] * sphere_speed.3[1]
                    + sphere_speed.3[2] * sphere_speed.3[2])
                    <= 1.0001;
            if static_sphere {
                let o_sq = super::math::dot(offset, offset);
                if e_sq > 1e-100 && p_sq > 1e-100 && e_sq * o_sq <= p_sq * 1e6 {
                    let local_vel = surface.local_motion().velocity;
                    let closure_approx = -(super::math::dot(local_vel, offset)
                        - super::math::dot(local_vel, edge)
                            * (super::math::dot(offset, edge) / e_sq))
                        / dist_line;
                    if closure_approx < -v_mag * 1e-4 - 1e-6 {
                        return None;
                    }
                    let bound = super::COLLISION_DISTANCE
                        + closure_approx.max(0.0) * dt.max(0.0)
                        + (dist_approx.abs() + sphere.radius().abs() + v_mag * dt.abs()) * 1e-4
                        + 1e-5;
                    if dist_approx > bound {
                        return None;
                    }
                }
            }
            let max_closure = v_mag * 1.001
                + (f64::from(sphere_speed.2).abs() + f64::from(mesh_speed.2).abs()) * 1.002
                + 1e-5;
            let bound = super::COLLISION_DISTANCE
                + max_closure * dt.max(0.0)
                + (dist_approx.abs() + sphere.radius().abs()) * 1e-5
                + 1e-5;
            if dist_approx > bound {
                return None;
            }
        }
    }
    let (distance, query_normal) = edge_projection(
        edge,
        offset,
        matrix,
        sphere.radius(),
        geometry.existing().map(|g| &g.inverse_squares[code]),
    );
    let closure =
        super::polyhedron::projected_speed(sphere, mesh, query_normal, sphere_speed, mesh_speed);
    // update_exact_mindist_events checks reachability before dispatching
    // BK, including its sector events (0x10017a87–0x10017aa4).
    if closure < 1e-19 {
        return None;
    }
    let reach_f64 = super::COLLISION_DISTANCE + closure * dt;
    let reach_err =
        (super::COLLISION_DISTANCE + closure.abs() * dt.abs()) * (32. * f64::EPSILON) + 1e-100;
    let dist_f64 = f64::from(distance);
    if reach_f64.is_finite() && reach_err.is_finite() {
        if dist_f64 >= reach_f64 + reach_err {
            return None;
        }
        if dist_f64 >= reach_f64 - reach_err {
            let reachable = add(load(super::COLLISION_DISTANCE), mul(load(closure), load(dt)));
            if load_single(distance) >= reachable {
                return None;
            }
        }
    } else {
        let reachable = add(load(super::COLLISION_DISTANCE), mul(load(closure), load(dt)));
        if load_single(distance) >= reachable {
            return None;
        }
    }
    finalize_face_sector(surface, triangle, matrix, code, geometry)
}

#[inline(never)]
fn finalize_face_sector(
    surface: &StaticSurface<'_>,
    triangle: &Triangle,
    matrix: M,
    code: usize,
    mut geometry: GeometrySlot<'_>,
) -> Option<FaceSector> {
    let anchor = &surface.anchor;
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
        geometry.get_or_alloc().map_or_else(local_normal, |g| {
            *g.sector_normals[edge].get_or_init(local_normal)
        }),
    );
    let velocity = anchor.velocity.map(f64::from);
    let v_dot = crate::numerics::dot3_to_double(
        [velocity[2], velocity[1], velocity[0]],
        [normal[2], normal[1], normal[0]],
    )
    .unwrap_or_else(|| store_double(dot(velocity, normal)));
    if v_dot >= 0. {
        return None;
    }
    let plane = add_world(surface.origin, transform(matrix, a));
    let v_sq = (velocity[0] * velocity[0] + velocity[1] * velocity[1]) + velocity[2] * velocity[2];
    let speed = if v_sq > 1e-200 && v_sq < 1e200 {
        let v_len = v_sq.sqrt();
        crate::numerics::certify_single(v_len, v_len * (32. * f64::EPSILON))
            .unwrap_or_else(|| store_single(square_root(squared(velocity))))
    } else {
        store_single(square_root(squared(velocity)))
    };
    Some(FaceSector {
        normal,
        plane,
        speed: f64::from(speed),
    })
}

#[inline]
fn edge_projection_fast(
    edge: V,
    offset: V,
    matrix: M,
    radius: f64,
    inverse_length_squared: f64,
) -> Option<(f32, V)> {
    if !inverse_length_squared.is_normal() || !radius.is_finite() {
        return None;
    }
    let e_sq = (edge[0] * edge[0] + edge[1] * edge[1]) + edge[2] * edge[2];
    let o_sq = (offset[0] * offset[0] + offset[1] * offset[1]) + offset[2] * offset[2];
    if !(e_sq > 1e-100 && e_sq < 1e100 && o_sq > 1e-100 && o_sq < 1e100) {
        return None;
    }
    let p = super::math::cross(edge, offset);
    let p_err: [f64; 3] = std::array::from_fn(|i| {
        let j = (i + 1) % 3;
        let k = (i + 2) % 3;
        if (edge[j] == 0.0 || offset[k] == 0.0) && (edge[k] == 0.0 || offset[j] == 0.0) {
            0.0
        } else {
            ((edge[j] * offset[k]).abs() + (edge[k] * offset[j]).abs()) * (4. * f64::EPSILON)
                + f64::MIN_POSITIVE
        }
    });
    let p_sq = (p[0] * p[0] + p[1] * p[1]) + p[2] * p[2];
    // Require sin(angle(edge, offset)) >= 1e-3 so f64 cross loses at most 10 bits,
    // leaving 43+ bits of precision (>19 bits above f32 publication).
    if !(p_sq > 1e-200 && p_sq < 1e200 && e_sq * o_sq <= p_sq * 1e6) {
        return None;
    }
    let dist_sq = p_sq * inverse_length_squared;
    if !(1e-200..1e200).contains(&dist_sq) {
        return None;
    }
    let distance = dist_sq.sqrt();
    let p_sq_err =
        2.0 * (p[0].abs() * p_err[0] + p[1].abs() * p_err[1] + p[2].abs() * p_err[2])
            + p_sq * (8.0 * f64::EPSILON);
    let dist_sq_err = p_sq_err * inverse_length_squared + dist_sq * (4.0 * f64::EPSILON);
    let dist_err = dist_sq_err / (2.0 * distance) + distance * (16.0 * f64::EPSILON);
    let gap = crate::numerics::certify_single(
        distance - radius,
        dist_err + (distance + radius.abs()) * (4.0 * f64::EPSILON) + f64::MIN_POSITIVE,
    )?;
    let factor = -inverse_length_squared / distance;
    if !factor.is_normal() {
        return None;
    }
    let factor_rel_err = dist_err / distance + 16.0 * f64::EPSILON;
    let l = super::math::cross(edge, p);
    let l_err: [f64; 3] = std::array::from_fn(|i| {
        let j = (i + 1) % 3;
        let k = (i + 2) % 3;
        if (edge[j] == 0.0 || (p[k] == 0.0 && p_err[k] == 0.0))
            && (edge[k] == 0.0 || (p[j] == 0.0 && p_err[j] == 0.0))
        {
            0.0
        } else {
            ((edge[j] * p[k]).abs() + (edge[k] * p[j]).abs()) * (4. * f64::EPSILON)
                + edge[j].abs() * p_err[k]
                + edge[k].abs() * p_err[j]
                + f64::MIN_POSITIVE
        }
    });
    let lot = transform(matrix, l);
    let mut normal = [0.; 3];
    for i in 0..3 {
        let row = matrix[i];
        let value = lot[i] * factor;
        let lot_zero = (row[0] == 0.0 || (l[0] == 0.0 && l_err[0] == 0.0))
            && (row[1] == 0.0 || (l[1] == 0.0 && l_err[1] == 0.0))
            && (row[2] == 0.0 || (l[2] == 0.0 && l_err[2] == 0.0));
        if lot_zero {
            normal[i] = value;
        } else {
            let lot_mag = (row[0] * l[0]).abs() + (row[1] * l[1]).abs() + (row[2] * l[2]).abs();
            let prop_err =
                row[0].abs() * l_err[0] + row[1].abs() * l_err[1] + row[2].abs() * l_err[2];
            let lot_err = prop_err + lot_mag * (8. * f64::EPSILON);
            let err = lot_err * factor.abs() + value.abs() * factor_rel_err + f64::MIN_POSITIVE;
            let rounded = crate::numerics::certify_single(value, err)?;
            normal[i] = f64::from(rounded);
        }
    }
    Some((gap, normal))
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
    let inverse = || {
        let sq = crate::numerics::dot3_to_double(edge, edge)
            .unwrap_or_else(|| store_double(squared(edge)));
        crate::numerics::div_to_double(1., sq)
    };
    let inverse_length_squared = cache.map_or_else(inverse, |slot| *slot.get_or_init(inverse));
    if let Some(result) =
        edge_projection_fast(edge, offset, matrix, radius, inverse_length_squared)
    {
        return result;
    }
    let perpendicular = cross_double(edge, offset);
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
#[inline]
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
fn moving_hull_face_transition(
    world: &PhysicsWorld,
    sphere: &Body,
    hull: &Body,
    faces: [[V; 3]; 2],
    base: f64,
    edge_hit: Option<f64>,
    limit: f64,
) -> Option<f64> {
    let start = base.max(sphere.motion_time()).max(hull.motion_time());
    // calc_next_event_BK passes the current best time to both sector tests
    // (0x1002d450–0x1002d49b). A retry delay is applied only afterwards.
    let end = edge_hit.map_or(world.next_psi_nominal, |dt| world.clock.time_seconds + dt);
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
    if best >= end {
        return None;
    }
    let clock = SweepClock::from_world(world);
    // Several ledges can enter face sectors at the same queue timestamp.
    // After the first fires, keep the others due even if the unrounded
    // crossing is just behind the clock. A rechecked ledge starts at now.
    if start < clock.time_seconds && clock.queued_time(best) == clock.time_seconds {
        return Some(0.);
    }
    let elapsed = best - clock.time_seconds;
    (elapsed > 1e-9 && elapsed <= limit).then_some(elapsed)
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
        && let Some(cached) = tracked.as_deref().and_then(|t| t.as_ref().static_root)
    {
        cached
    } else if cache_root
        && let Some(tracked) = tracked.as_deref_mut().and_then(TrackedAccess::as_mut)
    {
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
    } else {
        let (info, geometry) = tracked.map_or((None, None), |t| {
            let r = t.as_ref();
            (Some((r.feature, r.event_base)), r.geometry.as_deref())
        });
        face_collision_root(clock, surface, triangle, info, geometry)
    }?;
    let elapsed = selected - clock.time_seconds;
    // Preserve the original absolute prediction across input boundaries.
    // update_exact_mindist_events (0x10017870) can replace it with a retry.
    if elapsed > limit {
        return None;
    }
    Some(elapsed)
}

// p_minimize_BF (0x10030d78) transforms the sphere center to object
// space before measuring the plane distance. Subtracting world-space
// projections can put the f32 gap on the other side of a midpoint.
fn face_local_center(position: V, (origin, matrix): (V, M)) -> V {
    crate::numerics::transform_diff_to_double(position, origin, matrix).unwrap_or_else(|| {
        // 0x10018ca0 keeps the coordinate differences in x87 registers.
        let d: [E; 3] = std::array::from_fn(|i| sub_double(position[i], origin[i]));
        std::array::from_fn(|i| {
            let z = mul(d[2], load(matrix[2][i]));
            let y = mul(d[1], load(matrix[1][i]));
            let x = mul(d[0], load(matrix[0][i]));
            store_double(add(add(z, y), x))
        })
    })
}

fn face_gap(center: V, vertex: V, normal: V, radius: f64) -> (f64, bool) {
    // The two dot products and the subtraction of the radius stay wide
    // until the single-precision length store at 0x10030ead.
    let distance = sub(dot(center, normal), dot(vertex, normal));
    let gap = store_single(sub(distance.abs(), load(radius)));
    (f64::from(gap) + radius, distance < load(0.))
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
    let mut normal = super::math::compact_vector(matrix, local, false);
    let start = tracked.map_or(anchor.time, |(_, event_base)| event_base.max(anchor.time));
    let first = surface.position_at_base(start);
    let radius = sphere.radius();
    let value = radius + super::COLLISION_DISTANCE;
    let initial_local = face_local_center(first, (surface.origin, matrix));
    let (v0, reversed) = face_gap(initial_local, vertices[0], local, radius);
    if reversed {
        normal = normal.map(|v| -v);
    }
    let velocity = anchor.velocity.map(f64::from);
    let speed = crate::numerics::dot3_to_double(
        [velocity[2], velocity[1], velocity[0]],
        [normal[2], normal[1], normal[0]],
    )
    .unwrap_or_else(|| store_double(dot(velocity, normal)));
    if speed >= 0. {
        return None;
    }
    let normal_f32 = normal.map(|v| f64::from(v as f32));
    let max_speed = -crate::numerics::dot3_to_double(
        [velocity[2], velocity[1], velocity[0]],
        [normal_f32[2], normal_f32[1], normal_f32[0]],
    )
    .unwrap_or_else(|| store_double(dot(velocity, normal_f32)));
    if max_speed <= 0. {
        return None;
    }
    let end = clock.last_psi_seconds + clock.psi;
    let duration = end - start;
    if duration <= 0. {
        return None;
    }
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
        // Static and moving faces use the same IVP point/face sampler.
        // Rounding the transformed plane to binary64 before subtracting Z
        // can change the f32 queue timestamp at a half-way boundary.
        let n = if reversed { sample_plane.map(|v| -v) } else { sample_plane };
        raster_event_sampled(start, end, value, load(max_speed), load(v0), &|time, _| {
            super::polyhedron::point_face_sample_wide(
                anchor.position_at(time),
                (surface.origin, matrix),
                vertices[0],
                n,
            )
        })?
    };
    let center = anchor.position_at(selected);
    let local = inverse(matrix, super::math::sub(center, surface.origin));
    // Ball/face schedules the infinite-plane event while the current feature
    // is a face, then recalculates the closest feature at impact.
    (triangle.contains_projection(initial_local) || triangle.contains_projection(local))
        .then_some(selected)
}

fn add_world(a: V, b: V) -> V {
    super::math::add(a, b)
}

#[derive(Clone, Copy)]
pub(super) struct MovingFaceQuery<'a> {
    pub(super) mesh_ptr: usize,
    pub(super) triangle: &'a Triangle,
    pub(super) face_base: Option<f64>,
    pub(super) exact_hull: bool,
    pub(super) extra: u64,
    pub(super) limit: f64,
}

#[derive(Clone, Copy)]
struct MovingFaceWindow<'a> {
    anchor: &'a LinearAnchor,
    triangle: &'a Triangle,
    start: f64,
    end: f64,
    tracked_face: bool,
    exact_hull: bool,
}

/// A moving face's distance function samples both interpolation trajectories.
/// Freezing the mesh at query time and solving a linear plane crossing loses
/// its rotation, even when that rotation is small.
pub(super) fn moving_face_event_cached(
    world: &PhysicsWorld,
    sphere: &Body,
    mesh: &Body,
    query: MovingFaceQuery<'_>,
    cache: &mut super::events::MovingSweepCache,
) -> Option<f64> {
    let MovingFaceQuery {
        mesh_ptr,
        triangle,
        face_base,
        exact_hull,
        extra,
        limit,
    } = query;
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
    let window = MovingFaceWindow {
        anchor: &anchor,
        triangle,
        start,
        end,
        tracked_face,
        exact_hull,
    };
    let selected = if exact_hull && tracked_face {
        moving_face_root(world, sphere, mesh, window)
    } else {
        let key = super::events::MovingRootKey {
            sphere: sphere.id,
            body: mesh.id,
            mesh_ptr,
            feature: triangle.feature,
            kind: 0,
        };
        let revs = [
            sphere.query_revision,
            sphere.clock_revision,
            mesh.query_revision,
            mesh.clock_revision,
        ];
        if let Some(cached) = cache.get_face(&key, revs, start.to_bits(), extra) {
            cached
        } else {
            let computed = moving_face_root(world, sphere, mesh, window);
            cache.insert_face(key, revs, start.to_bits(), extra, computed);
            computed
        }
    }?;
    let elapsed = selected - world.clock.time_seconds;
    if elapsed > limit || (elapsed <= 0. && !tracked_face) {
        return None;
    }
    Some(elapsed)
}

fn moving_face_root(
    world: &PhysicsWorld,
    sphere: &Body,
    mesh: &Body,
    window: MovingFaceWindow<'_>,
) -> Option<f64> {
    let MovingFaceWindow {
        anchor,
        triangle,
        start,
        end,
        tracked_face,
        exact_hull,
    } = window;
    let solve = || {
        let [plane, sample_plane] = physics_planes(triangle);
        let sample = |time: f64| {
            let face_pose = mesh.pose_at(time);
            let position = anchor.position_at(time);
            super::polyhedron::point_face_sample(
                position,
                face_pose,
                triangle.vertices[0],
                sample_plane,
            )
        };
        let pose = mesh.object_pose(start);
        let center = face_local_center(anchor.position_at(start), pose);
        let radius = sphere.radius();
        let (initial, reversed) = face_gap(center, triangle.vertices[0], plane, radius);
        let side = if reversed { -1. } else { 1. };
        let normal = super::math::compact_vector(pose.1, plane, false)
            .map(|v| f64::from((v * side) as f32));
        let speed = super::polyhedron::projected_speed(
            sphere,
            mesh,
            normal,
            sphere.collision_speeds(),
            mesh.collision_speeds(),
        );
        let threshold = radius + super::COLLISION_DISTANCE;
        let sample = |time| sample(time) * side;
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
    if tracked_face {
        return Some(selected);
    }
    let (origin, matrix) = mesh.pose_at(selected);
    let position = anchor.position_at(selected);
    let local = inverse(matrix, super::math::sub(position, origin));
    triangle.contains_projection(local).then_some(selected)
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
        Self::from_parts(a, direction, matrix, h, threshold)
    }

    #[inline]
    fn from_parts(endpoint: V, direction: V, matrix: M, h: V, threshold: f64) -> Self {
        Self {
            endpoint,
            direction,
            plane: normalized(inverse(matrix, h), 4),
            plane_offset: 0.5 * threshold,
        }
    }

    pub(super) fn sample(&self, point: V, (origin, matrix): (V, M)) -> f64 {
        // The edge sampler (0x1002ad90) transforms a compact point and
        // two vectors with distinct x87 write boundaries. Rounding the
        // rotated point before translation can shift the queued event.
        let endpoint = super::math::compact_vertex_world(origin, matrix, self.endpoint);
        let h = cross_double(
            super::math::sub(endpoint, point),
            super::math::compact_vector(matrix, self.direction, false),
        );
        let distance = crate::numerics::length_to_double(h)
            .unwrap_or_else(|| store_double(square_root(squared(h))));
        let world_plane = super::math::compact_vector(matrix, self.plane, false);
        let projected = crate::numerics::dot3_add_to_double(
            [h[2], h[1], h[0]],
            [world_plane[2], world_plane[1], world_plane[0]],
            self.plane_offset,
        )
        .unwrap_or_else(|| store_double(add(dot(h, world_plane), load(self.plane_offset))));
        distance.min(projected)
    }
}

pub(super) fn moving_hull_edge_events(
    world: &PhysicsWorld,
    sphere: &Body,
    mesh: &Body,
    faces: [[V; 3]; 2],
    event_base: f64,
    limit: f64,
) -> (Option<f64>, Option<f64>) {
    let start = event_base.max(sphere.motion_time()).max(mesh.motion_time());
    let end = world.clock.last_psi_seconds + world.psi;
    if start >= end {
        return (None, None);
    }
    let center = sphere.object_pose(start).0;
    let (origin, matrix) = mesh.object_pose(start);
    let radius = sphere.radius();
    let [a, b, _] = faces[0];
    let local = inverse(matrix, super::math::sub(center, origin));
    let (gap, normal) = edge_projection(
        super::math::sub(b, a),
        super::math::sub(local, a),
        matrix,
        radius,
        None,
    );
    let speed = super::polyhedron::projected_speed(
        sphere,
        mesh,
        normal,
        sphere.collision_speeds(),
        mesh.collision_speeds(),
    );
    // update_exact_mindist_events applies the reach test before BK, so an
    // unreachable moving edge cannot change the retained half-edge either.
    let target = super::COLLISION_DISTANCE;
    if speed < 1e-19 || load_single(gap) >= add(load(target), mul(load(end - start), load(speed))) {
        return (None, None);
    }
    let threshold = radius + target;
    let edge = EdgeDistance::new(center, [a, b], (origin, matrix), threshold);
    let initial = edge.sample(center, (origin, matrix));
    let sample = |time| edge.sample(sphere.pose_at(time).0, mesh.pose_at(time));
    let surface = f64::from(0.001_f32) + f64::from(0.9_f32) * radius;
    let hit = collision_event(start, end, threshold, surface, speed, initial, &sample)
        .map(|t| t - world.clock.time_seconds);
    let transition =
        moving_hull_face_transition(world, sphere, mesh, faces, event_base, hit, limit);
    (hit.filter(|&t| t <= limit), transition)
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
    // The first sample uses the object cache that supplied the closest
    // vertex. Only the later samples request new poses at trial times.
    let initial = point_pair_value(center, compact_vertex_world(origin, matrix, vertex), direction);
    let mut selected = collision_event(
        start,
        end,
        target + radius,
        surface + radius * 0.5,
        speed,
        initial,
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
    if time - start < f64::from(1e-6_f32)
        && world.inserted_sphere_hull(sphere.id, mesh.id, start)
    {
        time = start;
    } else if time - start < f64::from(1e-6_f32) {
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

pub(super) fn moving_feature_event_cached(
    world: &PhysicsWorld,
    sphere: &Body,
    mesh: &Body,
    mesh_ptr: usize,
    triangle: &Triangle,
    limit: f64,
    cache: &mut super::events::MovingSweepCache,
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
    let now = world.clock.time_seconds;
    let key = super::events::MovingRootKey {
        sphere: sphere.id,
        body: mesh.id,
        mesh_ptr,
        feature: triangle.feature,
        kind: 1,
    };
    let revs = [
        sphere.query_revision,
        sphere.clock_revision,
        mesh.query_revision,
        mesh.clock_revision,
    ];
    let best = if let Some(cached) = cache.get_feature(&key, revs, start.to_bits(), now) {
        cached
    } else {
        let computed = moving_feature_root(world, sphere, mesh, triangle, start, end);
        cache.insert_feature(key, revs, start.to_bits(), now, computed);
        computed
    }?;
    let elapsed = best - now;
    (elapsed <= limit).then_some(elapsed)
}

fn moving_feature_root(
    world: &PhysicsWorld,
    sphere: &Body,
    mesh: &Body,
    triangle: &Triangle,
    start: f64,
    end: f64,
) -> Option<f64> {
    let center = sphere.object_pose(start).0;
    let (origin, matrix) = mesh.object_pose(start);
    let sphere_speed = sphere.collision_speeds();
    let mesh_speed = mesh.collision_speeds();
    let radius = sphere.radius() + super::COLLISION_DISTANCE;
    let speed = |normal: V| {
        let normal = normal.map(|v| f64::from(v as f32));
        super::polyhedron::projected_speed(sphere, mesh, normal, sphere_speed, mesh_speed)
    };
    let va = sphere.velocity.map(f64::from);
    let vb = mesh.velocity.map(f64::from);
    let v_bound = ((va[0] - vb[0]).abs() + (va[1] - vb[1]).abs() + (va[2] - vb[2]).abs()) * 1.001
        + (f64::from(sphere_speed.2).abs() + f64::from(mesh_speed.2).abs()) * 1.002
        + 1e-6;
    let mut best = end;
    for edge in 0..3 {
        let a = triangle.vertices[edge];
        let b = triangle.vertices[(edge + 1) % 3];
        let delta = super::math::sub(b, a);
        let point = add_world(origin, transform(matrix, a));
        let offset = super::math::sub(point, center);
        let dt_max = (best - start).max(0.0);
        let max_reach = radius + v_bound * dt_max + 1e-5;

        // Fast edge rejection: skip expensive normalizations & EdgeDistance::new
        // when the edge line is clearly inside radius or unreachable before `best`.
        let delta_sq = super::math::dot(delta, delta);
        let world_delta = transform(matrix, delta);
        let h_approx = super::math::cross(offset, world_delta);
        let edge_dist_approx = (super::math::dot(h_approx, h_approx) / delta_sq).sqrt();
        let edge_possible = !edge_dist_approx.is_finite()
            || (edge_dist_approx >= radius - 1e-5 && edge_dist_approx <= max_reach);
        if edge_possible {
            let direction = normalized(delta, 3);
            let world_dir = transform(matrix, direction);
            let h = cross_double(offset, world_dir);
            let start_distance = crate::numerics::length_to_double(h)
                .unwrap_or_else(|| store_double(square_root(squared(h))));
            if start_distance > radius {
                let lot = normalized(cross_double(h, world_dir), 4);
                let spd = speed(lot);
                if spd > 0. && (start_distance - radius) <= spd * dt_max * (1.0 + 1e-12) + 1e-12 {
                    let distance = EdgeDistance::from_parts(a, direction, matrix, h, radius);
                    let sample = |time| distance.sample(sphere.pose_at(time).0, mesh.pose_at(time));
                    if let Some(time) =
                        raster_event(start, best, radius, spd, start_distance, sample)
                        && time > world.clock.time_seconds
                    {
                        let (origin, matrix) = mesh.pose_at(time);
                        let center =
                            inverse(matrix, super::math::sub(sphere.pose_at(time).0, origin));
                        let along = store_double(div(
                            dot(super::math::sub(center, a), delta),
                            squared(delta),
                        ));
                        if (0.0..=1.0).contains(&along) {
                            best = time;
                        }
                    }
                }
            }
        }

        // Fast vertex rejection: skip normalization & square_root when clearly
        // inside radius or unreachable before `best`.
        let vert_dist_approx = length(offset);
        let dt_max = (best - start).max(0.0);
        let vert_possible = !vert_dist_approx.is_finite()
            || (vert_dist_approx >= radius - 1e-5
                && vert_dist_approx <= radius + v_bound * dt_max + 1e-5);
        if vert_possible {
            let distance = crate::numerics::length_to_double(offset)
                .unwrap_or_else(|| store_double(square_root(squared(offset))));
            if distance > radius {
                let normal = normalized(super::math::sub(center, point), 4);
                let spd = speed(normal);
                if spd > 0. && (distance - radius) <= spd * dt_max * (1.0 + 1e-12) + 1e-12 {
                    let sample = |time| {
                        let (origin, matrix) = mesh.pose_at(time);
                        let point = add_world(origin, transform(matrix, a));
                        let offset = super::math::sub(sphere.pose_at(time).0, point);
                        let distance = crate::numerics::length_to_double(offset)
                            .unwrap_or_else(|| store_double(square_root(squared(offset))));
                        let projected =
                            store_double(mul(dot(offset, normal), load_single(1.2_f32)));
                        distance.min(projected)
                    };
                    if let Some(time) = raster_event(start, best, radius, spd, distance, sample)
                        && time > world.clock.time_seconds
                    {
                        best = time;
                    }
                }
            }
        }
    }
    (best < end).then_some(best)
}

fn squared(v: V) -> E {
    add(
        add(mul(load(v[0]), load(v[0])), mul(load(v[1]), load(v[1]))),
        mul(load(v[2]), load(v[2])),
    )
}
#[inline]
fn normalized_4_fast(v: V) -> Option<V> {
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
        return unsafe { normalized_4_fast_v3(v) };
    }
    normalized_4_fast_impl::<false>(v)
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
unsafe fn normalized_4_fast_v3(v: V) -> Option<V> {
    normalized_4_fast_impl::<true>(v)
}

#[inline(always)]
fn normalized_4_fast_impl<const HW_FMA: bool>(v: V) -> Option<V> {
    use crate::numerics::{certify_double_sum, safe_f64_for_mul, two_prod_err_opt, two_sum};

    if !(safe_f64_for_mul(v[0]) & safe_f64_for_mul(v[1]) & safe_f64_for_mul(v[2])) {
        return None;
    }
    let p0 = v[0] * v[0];
    let p1 = v[1] * v[1];
    let p2 = v[2] * v[2];
    let e0 = two_prod_err_opt::<HW_FMA>(v[0], v[0], p0);
    let e1 = two_prod_err_opt::<HW_FMA>(v[1], v[1], p1);
    let e2 = two_prod_err_opt::<HW_FMA>(v[2], v[2], p2);
    let (s01, t01) = two_sum(p0, p1);
    let (sq_hi, t2) = two_sum(s01, p2);
    let sq_lo = (t01 + t2) + ((e0 + e1) + e2);
    if !(1e-200..1e200).contains(&sq_hi) {
        return None;
    }
    // 5 Newton steps after the high-word seed converge to < 2^-93 relative error,
    // so inverse_sqrt(squared(v), 4) matches exact 1/sqrt(v·v) to within ~4 PC64 ULPs.
    let inv_hi = 1.0 / sq_hi.sqrt();
    let r2_hi = inv_hi * inv_hi;
    let r2_lo = two_prod_err_opt::<HW_FMA>(inv_hi, inv_hi, r2_hi);
    let prod_hi = sq_hi * r2_hi;
    let prod_lo = two_prod_err_opt::<HW_FMA>(sq_hi, r2_hi, prod_hi) + sq_hi * r2_lo + sq_lo * r2_hi;
    let rem = (1.0 - prod_hi) - prod_lo;
    let inv_lo = 0.5 * inv_hi * rem;

    let mut out = [0.0; 3];
    for i in 0..3 {
        let a = v[i];
        if a == 0.0 {
            out[i] = a;
            continue;
        }
        let p = a * inv_hi;
        let tail = two_prod_err_opt::<HW_FMA>(a, inv_hi, p) + a * inv_lo;
        let uncertainty = p.abs() * 2.0_f64.powi(-59);
        out[i] = certify_double_sum(p, tail, uncertainty)?;
    }
    Some(out)
}

fn normalized(v: V, refinements: usize) -> V {
    if refinements == 4
        && let Some(certified) = normalized_4_fast(v)
    {
        return certified;
    }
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
    if let Some(fast) = crate::numerics::inverse_sqrt_fast(square, refinements) {
        return fast;
    }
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
    sector_time: Option<f64>,
    elapsed: f64,
    limit: f64,
) -> Option<f64> {
    let sphere = surface.sphere;
    let anchor = &surface.anchor;
    let base = tracked.map_or(anchor.time, |p| p.event_base.max(anchor.time));
    let base = sector_time.map_or(base, |t| t.max(base));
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
            || sector_time == Some(base)
            || tracked.is_some_and(|p| p.event_base == base && p.sector_serial != 0);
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
    let roots = if let Some(q) = tracked.as_deref_mut()
        && matches!(q.as_ref().feature, super::proximity::Feature::Vertex(_))
    {
        vertex_prediction(clock, surface, triangle, q, cache_roots).1
    } else if cache_roots
        && let Some(cached) = tracked.as_deref().and_then(|t| t.as_ref().collision_roots)
    {
        cached
    } else if cache_roots
        && let Some(tracked) = tracked.as_deref_mut().and_then(TrackedAccess::as_mut)
    {
        let info = (tracked.feature, tracked.event_base);
        let computed = feature_roots(
            clock,
            surface,
            triangle,
            Some(info),
            GeometrySlot::Mut(&mut tracked.geometry),
        );
        tracked.collision_roots = Some(computed);
        computed
    } else {
        let (info, geometry) = tracked.map_or((None, None), |t| {
            let r = t.as_ref();
            (Some((r.feature, r.event_base)), r.geometry.as_deref())
        });
        feature_roots(clock, surface, triangle, info, GeometrySlot::Read(geometry))
    };
    if roots.is_empty() {
        return None;
    }
    let mut best: Option<f64> = None;
    for i in 0..roots.len as usize {
        let elapsed = roots.times[i] - clock.time_seconds;
        let retry = (roots.retry_mask & (1 << i)) != 0;
        if (elapsed > 0. || retry) && elapsed <= limit {
            best = Some(best.map_or(elapsed, |b| b.min(elapsed)));
        }
    }
    best
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct CollisionRoots {
    times: [f64; 6],
    len: u8,
    retry_mask: u8,
}

impl CollisionRoots {
    #[inline]
    fn push(&mut self, time: f64, retry: bool) {
        let idx = self.len as usize;
        self.times[idx] = time;
        if retry {
            self.retry_mask |= 1 << idx;
        }
        self.len += 1;
    }

    #[inline]
    pub(super) fn is_empty(&self) -> bool {
        self.len == 0
    }
}

fn feature_roots(
    clock: SweepClock,
    surface: &StaticSurface<'_>,
    triangle: &Triangle,
    tracked: Option<(super::proximity::Feature, f64)>,
    mut geometry: GeometrySlot<'_>,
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
    let radius = sphere.radius() + super::COLLISION_DISTANCE;
    // A retained vertex also tests a projected plane. Neither an AABB
    // nor a Euclidean sphere sweep can reject that event.
    if let Some((super::proximity::Feature::Vertex(code), base)) = tracked {
        let mut roots = CollisionRoots::default();
        let point = triangle.vertices[code % 3];
        if let Some((time, retry)) =
            solve_vertex_feature_hit(surface, point, Some(base), radius, end)
        {
            roots.push(time, retry);
        }
        return roots;
    }
    let &LocalMotion {
        position: p,
        velocity: local_velocity,
    } = surface.local_motion();
    let (s_min, s_max) = surface.swept_aabb(duration, radius);
    // Once the nearest feature has been identified, only that feature
    // contributes a collision event. Vertex/edge sector crossings above
    // replace the query and will schedule the next feature separately.
    let active_edge_idx = match tracked {
        Some((super::proximity::Feature::Edge(code), _)) => {
            Some(if code < 3 { code } else { (code + 2) % 3 })
        }
        _ => None,
    };
    if active_edge_idx.is_none() {
        let [v0, v1, v2] = triangle.vertices;
        for k in 0..3 {
            let t_min = v0[k].min(v1[k]).min(v2[k]);
            let t_max = v0[k].max(v1[k]).max(v2[k]);
            if s_max[k] < t_min || s_min[k] > t_max {
                return CollisionRoots::default();
            }
        }
    }
    // A triangle can contribute at most one root per edge and per vertex.
    let mut roots = CollisionRoots::default();
    for edge in 0..3 {
        if let Some(active_edge) = active_edge_idx
            && edge != active_edge
        {
            continue;
        }
        let a = triangle.vertices[edge];
        let b = triangle.vertices[(edge + 1) % 3];
        // Per-edge AABB reject for non-active edges before dot/div/sphere_toi.
        let test_edge = active_edge_idx == Some(edge)
            || !(s_max[0] < a[0].min(b[0])
                || s_min[0] > a[0].max(b[0])
                || s_max[1] < a[1].min(b[1])
                || s_min[1] > a[1].max(b[1])
                || s_max[2] < a[2].min(b[2])
                || s_min[2] > a[2].max(b[2]));
        let offset = super::math::sub(p, a);
        if test_edge && (tracked.is_none() || active_edge_idx == Some(edge)) {
            let delta = super::math::sub(b, a);
            let length2 = super::math::dot(delta, delta);
            let inv_length2 = 1.0 / length2;
            let projected = super::math::sub(
                offset,
                scale(delta, super::math::dot(offset, delta) * inv_length2),
            );
            let projected_velocity = super::math::sub(
                local_velocity,
                scale(delta, super::math::dot(local_velocity, delta) * inv_length2),
            );
            if let Some(candidate) =
                super::collision::sphere_toi(projected, projected_velocity, radius, duration)
            {
                let along = super::math::dot(
                    super::math::add(offset, scale(local_velocity, candidate)),
                    delta,
                ) / length2;
                let active_matches = active_edge_idx == Some(edge);
                if active_matches || (0.0..=1.0).contains(&along) {
                    if let Some((time, retry)) = solve_edge_feature_hit(
                        clock,
                        surface,
                        triangle,
                        tracked,
                        &mut geometry,
                        edge,
                        candidate,
                        p,
                        local_velocity,
                        radius,
                        end,
                    ) {
                        roots.push(time, retry);
                    }
                }
            }
        }
        if tracked.is_none()
            && a[0] >= s_min[0]
            && a[0] <= s_max[0]
            && a[1] >= s_min[1]
            && a[1] <= s_max[1]
            && a[2] >= s_min[2]
            && a[2] <= s_max[2]
            && super::collision::sphere_toi(offset, local_velocity, radius, duration).is_some()
        {
            if let Some((time, retry)) = solve_vertex_feature_hit(surface, a, None, radius, end) {
                roots.push(time, retry);
            }
        }
    }
    roots
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn solve_edge_feature_hit(
    clock: SweepClock,
    surface: &StaticSurface<'_>,
    triangle: &Triangle,
    tracked: Option<(super::proximity::Feature, f64)>,
    geometry: &mut GeometrySlot<'_>,
    edge: usize,
    candidate: f64,
    p: V,
    local_velocity: V,
    radius: f64,
    end: f64,
) -> Option<(f64, bool)> {
    let sphere = surface.sphere;
    let anchor = &surface.anchor;
    let matrix = surface.basis();
    let position = |time| anchor.position_at(time);
    let velocity = anchor.velocity.map(f64::from);
    let directed_edge = |feature: super::proximity::Feature| {
        let (a, b) = feature.edge_vertices();
        (matches!(feature, super::proximity::Feature::Edge(_))
            && ((a == edge && b == (edge + 1) % 3) || (b == edge && a == (edge + 1) % 3)))
            .then_some((a, b))
    };
    let active = tracked.and_then(|(feature, _)| directed_edge(feature));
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
    let mut start = tracked.map_or(anchor.time, |(_, event_base)| event_base.max(anchor.time));
    if active.is_none() {
        if along_start < 0. && along_speed > 0. {
            start = start.max(anchor.time - along_start / along_speed);
        } else if along_start > 1. && along_speed < 0. {
            start = start.max(anchor.time + (1. - along_start) / along_speed);
        }
    }
    start = clock.last_psi_seconds + f64::from((start - clock.last_psi_seconds) as f32);
    // Fixed ledges use the same BK sampler as moving ones. Keep the
    // translation in the compact vertex transform until the final store.
    let point = super::math::compact_vertex_world(surface.origin, matrix, a);
    let geom = geometry.get_or_alloc();
    let unit = || normalized(edge_direction, 3);
    let direction = super::math::compact_vector(
        matrix,
        geom.map_or_else(unit, |g| *g.directions[code].get_or_init(unit)),
        false,
    );
    let start_position = position(start);
    let cross_at_start = cross_double(super::math::sub(point, start_position), direction);
    let plane = normalized(cross_at_start, 4);
    let plane_offset = 0.5 * radius;
    let distance = |h: V| {
        let d = crate::numerics::length_to_double(h)
            .unwrap_or_else(|| store_double(square_root(squared(h))));
        let proj = crate::numerics::dot3_add_to_double(
            [h[2], h[1], h[0]],
            [plane[2], plane[1], plane[0]],
            plane_offset,
        )
        .unwrap_or_else(|| store_double(add(dot(h, plane), load(plane_offset))));
        d.min(proj)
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
        geom.map(|g| &g.inverse_squares[code]),
    );
    let initial = distance(cross_at_start);
    let time = if active.is_some() && initial <= radius {
        // calc_next_event_BK calls the same collision bracket
        // as BP with the edge-specific surface at 0x1002d281.
        let [a, b] = surface.speeds();
        let speed = super::polyhedron::projected_speed(sphere, surface.body, normal, a, b);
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
        let projected_speed = -crate::numerics::dot3_to_double(
            [velocity[2], velocity[1], velocity[0]],
            [normal[2], normal[1], normal[0]],
        )
        .unwrap_or_else(|| store_double(dot(velocity, normal)));
        raster_event(start, end, radius, projected_speed, initial, sample)
    }?;
    let local = inverse(matrix, super::math::sub(position(time), surface.origin));
    let along = super::math::dot(super::math::sub(local, a), edge_direction) / edge_square;
    if active.is_some() || (0.0..=1.0).contains(&along) {
        let retry = active.is_some() && time - start < f64::from(1e-6_f32);
        Some((time, retry))
    } else {
        None
    }
}

#[inline(never)]
fn solve_vertex_feature_hit(
    surface: &StaticSurface<'_>,
    a: V,
    active: Option<f64>,
    radius: f64,
    end: f64,
) -> Option<(f64, bool)> {
    let sphere = surface.sphere;
    let anchor = &surface.anchor;
    let matrix = surface.basis();
    let position = |time| anchor.position_at(time);
    let velocity = anchor.velocity.map(f64::from);
    let point = add_world(surface.origin, transform(matrix, a));
    // A rechecked edge can become a vertex partway through the PSI.
    // Its new raster starts at that query's time.
    let start = active.map_or(anchor.time, |base| base.max(anchor.time));
    let sample = |time| {
        let d = super::math::sub(point, position(time));
        crate::numerics::length_to_double(d)
            .unwrap_or_else(|| store_double(square_root(squared(d))))
    };
    let start_position = position(start);
    let difference = super::math::sub(start_position, point);
    let normal = normalized(difference, 4).map(|v| f64::from(v as f32));
    let initial = crate::numerics::length_to_double(difference)
        .unwrap_or_else(|| store_double(square_root(squared(difference))));
    let time = if active.is_some() {
        // calc_next_event_BP (0x1002c409) uses the point-pair solver
        // on either side of the margin, including a grazing pass where
        // only the virtual plane crosses the threshold between samples.
        let direction = normal.map(|v| -v);
        let sample = |time| point_pair_value(position(time), point, direction);
        let [a, b] = surface.speeds();
        let speed = super::polyhedron::projected_speed(sphere, surface.body, normal, a, b);
        let gap = f64::from((initial - sphere.radius()) as f32);
        if speed < 1e-19
            || load(gap)
                >= add(
                    load(super::COLLISION_DISTANCE),
                    mul(load(end - start), load(speed)),
                )
        {
            return None;
        }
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
        let projected_speed = -crate::numerics::dot3_to_double(
            [velocity[2], velocity[1], velocity[0]],
            [normal[2], normal[1], normal[0]],
        )
        .unwrap_or_else(|| store_double(dot(velocity, normal)));
        raster_event(start, end, radius, projected_speed, initial, sample)
    }?;
    // The queue can delay a sub-microsecond root beyond the
    // current input frame. Keep it until queued_collision has
    // applied the delay relative to the original query time.
    let retry = active.is_some() && time - start < f64::from(1e-6_f32);
    Some((time, retry))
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
    let bits = speed.to_bits();
    if (bits as u64) & 0x7ff == 0 {
        let d = store_double(speed);
        if d.is_normal() {
            return load(crate::numerics::div_to_double(1., d));
        }
    }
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
    let v0 = store_double(initial);
    // Fast certified tick-0 unreachable reject before computing 1/max_speed.
    let speed_f64 = store_double(max_speed);
    if speed_f64 > 0.
        && speed_f64.is_finite()
        && v0.is_finite()
        && value.is_finite()
        && start.is_finite()
        && end.is_finite()
    {
        let dt = (end - start).max(0.0);
        let bound = dt * speed_f64 * (1.0 + 1e-11) + (v0.abs() + value.abs()) * 1e-12 + 1e-300;
        if v0 - value > bound {
            return None;
        }
    }
    raster_search(
        (start, v0, 0),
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
    let inv_f64 = store_double(inverse);
    for _ in 0..MAX_TICKS {
        let safe_f64 = (v0 - value) * inv_f64;
        let rem_f64 = t0 - end;
        let exit_margin = ((v0.abs() + value.abs()) * inv_f64.abs() + t0.abs() + end.abs())
            * (16. * f64::EPSILON)
            + 1e-300;
        if safe_f64.is_finite() && rem_f64.is_finite() && rem_f64 + safe_f64 > exit_margin {
            return None;
        }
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
    fn moving_edge_sample_adds_translation_before_rounding_y() {
        // Rounding the rotated endpoint before translation moves Y by one
        // binary64 unit and changes the queued binary32 time.
        let edge = EdgeDistance {
            endpoint: [-0.5344443321228027, -0.5377815961837769, 0.7290005087852478],
            direction: [0.05092163355447584, 0.04104179710527434, 0.9978589870951259],
            plane: [0.17288323430911096, -0.9844331238076283, 0.03166720772622614],
            plane_offset: 0.5 * (2. + super::super::COLLISION_DISTANCE),
        };
        let matrix = [
            [-0.0002318157645769042, -0.9999999713214688, -0.000060154076487503594],
            [-0.9918054408347853, 0.00022223102280624022, 0.12775726258765085],
            [-0.12775724555565826, 0.00008927728785569633, -0.9918054639079165],
        ];
        let origin = [1963.9331277091474, -2068.0126222287695, -838.1444700075143];
        let point = [1964.5467112950025, -2064.910782456276, -845.1738752293676];
        assert_eq!(edge.sample(point, (origin, matrix)), 2.010000219381883);
    }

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

    fn sphere_on_mesh(triangle: &Triangle, position: V, velocity: [f32; 3]) -> PhysicsWorld {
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
                material: Material { friction: 0., elasticity: 0. },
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
                    position,
                    velocity,
                    ..Default::default()
                },
                shape: Shape::Sphere(2.),
                material: Material { friction: 0., elasticity: 0. },
                fixed: false,
                frozen: false,
                collision_enabled: true,
                group: String::new(),
            })
            .unwrap();
        world
    }

    #[test]
    fn sector_key_one_f32_step_after_another_query_is_not_skipped() {
        use super::super::proximity::Feature;
        let last = 15.606061071157455;
        let clock = SweepClock {
            last_psi_seconds: last,
            time_seconds: 15.607754017109983,
            psi: 1. / 66.,
            next_psi_nominal: last + 1. / 66.,
        };
        let mut tracked = Tracked {
            feature: Feature::Edge(1),
            serial: 1,
            event_base: last,
            sector_serial: 0,
            last_collision: None,
            collision_roots: None,
            static_root: None,
            face_sector: None,
            geometry: None,
        };
        let next = 15.607754017342813;
        let dt = next - clock.time_seconds;
        assert!(dt > 0. && dt < 1e-9);
        assert_eq!(sector_elapsed(clock, &tracked, next, clock.psi), Some(dt));
        assert_eq!(
            sector_elapsed(clock, &tracked, clock.time_seconds, clock.psi),
            Some(0.)
        );
        tracked.event_base = clock.time_seconds;
        assert_eq!(
            sector_elapsed(clock, &tracked, clock.time_seconds, clock.psi),
            None
        );
    }

    #[test]
    fn retained_vertex_detects_grazing_plane_even_when_the_sphere_misses() {
        use super::super::proximity::Feature;
        // Two tower ledges, translated so the active vertex is at zero.
        // The original queue fires inside this PSI despite both passes
        // staying a little over 2.01 units from the vertex.
        let tri = Triangle {
            vertices: [[-5., 4., -1.], [0.; 3], [0., 0., -2.]],
            feature: 0,
        };
        for (offset, velocity, expected) in [
            (
                [1.552419461801037, 1.1904385845273282, 1.4499607180785006],
                [-3.1717482_f32, 9.326124, -90.34574],
                0.01482784828749,
            ),
            (
                [1.865147943915872, 1.2542428171682332, -0.8613449177405528],
                [-85.330666_f32, 32.76845, 3.4507258],
                0.01455901565253,
            ),
        ] {
            let sweep = |velocity| {
                let mut world = sphere_on_mesh(&tri, offset, velocity);
                world.bodies.get_mut(&2).unwrap().sleeping = false;
                world.next_psi_nominal = world.psi;
                let mesh = world.bodies.get(&1).unwrap();
                let sphere = world.bodies.get(&2).unwrap();
                let surface = StaticSurface::new(mesh, sphere, [0.; 3]);
                let clock = SweepClock::from_world(&world);
                let radius = sphere.radius() + super::super::COLLISION_DISTANCE;
                let toi = super::super::collision::sphere_toi(
                    offset,
                    velocity.map(f64::from),
                    radius,
                    clock.psi,
                );
                assert!(toi.is_none());
                let tracked = Some((Feature::Vertex(4), 0.));
                feature_roots(clock, &surface, &tri, tracked, GeometrySlot::Read(None))
            };
            let roots = sweep(velocity);
            assert_eq!(roots.len, 1);
            assert!(
                (roots.times[0] - expected).abs() < 1e-7,
                "{}",
                roots.times[0]
            );
            assert!(sweep(velocity.map(|v| -v)).is_empty());
        }
    }

    #[test]
    fn a_deferred_sector_discards_the_later_vertex_hit() {
        use super::super::proximity::Feature;
        // A stone sphere just after the sector callback. Native schedules
        // another sector event here. A neighboring query keeps the hit.
        let tri = Triangle {
            vertices: [
                [6226.693359375, -5491.93310546875, -1973.625244140625],
                [6226.76513671875, -5492.18017578125, -1973.5416259765625],
                [6226.693359375, -5492.13525390625, -1973.7088623046875],
            ],
            feature: 0,
        };
        let position = [6228.6274281361575, -5491.917611784855, -1974.2703878763737];
        let mut world = sphere_on_mesh(&tri, position, [-22.125496, -2.0713453, -8.552176]);
        world.bodies.get_mut(&2).unwrap().sleeping = false;
        world.next_psi_nominal = world.psi;
        let mesh = world.bodies.get(&1).unwrap();
        let sphere = world.bodies.get(&2).unwrap();
        let surface = StaticSurface::new(mesh, sphere, [0.; 3]);
        let clock = SweepClock::from_world(&world);
        let mut tracked = Tracked {
            feature: Feature::Vertex(4),
            serial: 1,
            event_base: 0.,
            sector_serial: 2,
            last_collision: None,
            collision_roots: None,
            static_root: None,
            face_sector: None,
            geometry: None,
        };
        let hit = feature_roots(
            clock,
            &surface,
            &tri,
            Some((tracked.feature, 0.)),
            GeometrySlot::Read(None),
        );
        assert_eq!(hit.len, 1);
        assert!((hit.times[0] - 0.00039633624).abs() < 1e-8);
        for cache in [false, true, true] {
            let mut query = TrackedAccess::Mut(&mut tracked);
            let sector = vertex_transition(clock, &surface, &tri, &mut query, clock.psi, cache);
            assert!(sector.unwrap() > hit.times[0]);
            let collision =
                feature_event(clock, &surface, &tri, Some(&mut query), clock.psi, cache);
            assert!(collision.is_none());
        }
    }

    #[test]
    fn retained_face_does_not_schedule_a_nearby_edge() {
        use super::super::proximity::Feature;
        let tri = Triangle {
            vertices: [[-2., 0., 0.], [2., 0., 0.], [0., 0., 3.]],
            feature: 0,
        };
        let mut world = sphere_on_mesh(&tri, [0., 2.05, 0.001], [0., -12., 0.]);
        world.bodies.get_mut(&2).unwrap().sleeping = false;
        world.next_psi_nominal = world.psi;
        let mesh = world.bodies.get(&1).unwrap();
        let sphere = world.bodies.get(&2).unwrap();
        let surface = StaticSurface::new(mesh, sphere, [0.; 3]);
        let clock = SweepClock::from_world(&world);
        let roots = |f| {
            feature_roots(
                clock,
                &surface,
                &tri,
                Some((f, 0.)),
                GeometrySlot::Read(None),
            )
        };
        assert_eq!(roots(Feature::Face(0)).len, 0);
        assert_eq!(roots(Feature::Edge(0)).len, 1);
    }

    #[test]
    fn immediate_vertex_crossing_delays_the_edge_solver_until_the_native_queue_key() {
        use super::super::proximity::Feature;

        // HS13, 264 Hz. The vertex crossing is less than a microsecond into
        // this PSI. Both keys were read from the original time manager.
        let triangle = Triangle {
            vertices: [
                [3.120486259460449, 27.795516967773438, 3.2768993377685547],
                [2.3581414222717285, 27.89551544189453, 3.8160018920898438],
                [3.210141897201538, 27.898094177246094, 3.3831963539123535],
            ],
            feature: 0,
        };
        let origin = [340.2337341308594, -657.1228637695313, -613.765869140625];
        let position = [342.7101819270051, -627.818269122068, -611.6796275711629];
        let mut world = sphere_on_mesh(&triangle, position, [-9.322622, 1.6297189, 9.63011]);
        // A newly inserted core stays asleep until the first PSI.
        world.bodies.get_mut(&2).unwrap().sleeping = false;
        world.next_psi_nominal = world.psi;
        let mesh = world.bodies.get(&1).unwrap();
        let sphere = world.bodies.get(&2).unwrap();
        let surface = StaticSurface::new(mesh, sphere, origin);
        let clock = SweepClock::from_world(&world);
        let mut tracked = Tracked {
            feature: Feature::Vertex(0),
            serial: 0,
            event_base: 0.,
            sector_serial: 0,
            last_collision: None,
            collision_roots: None,
            static_root: None,
            face_sector: None,
            geometry: None,
        };
        for cache in [false, true] {
            let mut access = TrackedAccess::Mut(&mut tracked);
            let crossing =
                vertex_transition(clock, &surface, &triangle, &mut access, clock.psi, cache)
                    .expect("vertex sector transition");
            assert_eq!((crossing as f32).to_bits(), 0x3aff_146b);
        }
        tracked.feature = Feature::Edge(4);
        tracked.event_base = clock.queued_time(tracked.static_root.unwrap().unwrap());
        tracked.invalidate_predictions();
        let mut access = TrackedAccess::Mut(&mut tracked);
        let hit = feature_event(clock, &surface, &triangle, Some(&mut access), clock.psi, true)
            .expect("edge collision");
        assert_eq!((hit as f32).to_bits(), 0x3c40_66da);
    }

    #[test]
    fn fixed_edge_sample_preserves_the_native_queue_time() {
        // Storing the rotated endpoint before adding the translation puts
        // this impact one f32 queue slot early, changing the next orientation.
        let triangle = Triangle {
            vertices: [
                [177.72470092773438, -2.033964157104492, -80.66958618164063],
                [177.95919799804688, -2.223381996154785, -79.94331359863281],
                [177.76968383789063, -2.033964157104492, -79.93861389160156],
            ],
            feature: 0,
        };
        let origin = [425.3774108886719, -952.4793701171875, -358.935302734375];
        let matrix = [
            [-1.4901161571323485e-7, -0.9999999999999849, -8.940696621939637e-8],
            [2.9802316225957526e-8, -8.940697071579962e-8, 0.9999999999999956],
            [-0.9999999999999885, 1.4901161299318844e-7, 2.980232949312267e-8],
        ];
        let anchor = LinearAnchor {
            time: 99.1363665908575,
            position: [427.7012949657432, -1032.7289835934685, -534.6931020163273],
            velocity: [-2.6735883, -17.598974, 0.9026605],
        };
        let start = anchor.time;
        let psi = 1. / 66.;
        let clock = SweepClock {
            time_seconds: start,
            last_psi_seconds: start,
            psi,
            next_psi_nominal: start + psi,
        };
        let world = sphere_on_mesh(&triangle, anchor.position, anchor.velocity);
        let mesh = world.bodies.get(&1).unwrap();
        let sphere = world.bodies.get(&2).unwrap();
        let mut surface = StaticSurface::new(mesh, sphere, origin);
        surface.basis.set(matrix).unwrap();
        surface.anchor = anchor;
        let roots = feature_roots(
            clock,
            &surface,
            &triangle,
            Some((super::super::proximity::Feature::Edge(3), start)),
            GeometrySlot::Read(None),
        );
        let hit = roots.times[..usize::from(roots.len)]
            .iter()
            .copied()
            .reduce(f64::min)
            .unwrap();
        assert_eq!(clock.queued_time(hit), 99.13637970159289);
    }

    #[test]
    fn tilted_face_uses_local_gap_before_the_first_secant() {
        let triangle = Triangle {
            vertices: [
                [0., 2.499993324279785, -12.499968528747559],
                [-2.4999938011169434, 2.499993324279785, -15.277739524841309],
                [-2.4999938011169434, 2.499993324279785, -12.499968528747559],
            ],
            feature: 0,
        };
        let origin = [1083.311767578125, -1404.9190673828125, -777.6350708007813];
        let matrix = [
            [1.2038887277545512e-6, 0.10089948793799493, 0.9948966244451737],
            [4.402429767442977e-7, 0.9948966244457448, -0.10089948793858557],
            [-0.9999999999991783, 5.594680076576042e-7, 1.153324540529698e-6],
        ];
        let anchor = LinearAnchor {
            time: 137.3333374261856,
            position: [1070.9089004829282, -1399.117515511935, -776.3135884083571],
            velocity: [25.026253, -14.06588, 3.7744546],
        };
        let start = anchor.time;
        let psi = 1. / 66.;
        let clock = SweepClock {
            time_seconds: start,
            last_psi_seconds: start,
            psi,
            next_psi_nominal: start + psi,
        };
        let world = sphere_on_mesh(&triangle, anchor.position, anchor.velocity);
        let mesh = world.bodies.get(&1).unwrap();
        let sphere = world.bodies.get(&2).unwrap();
        let mut surface = StaticSurface::new(mesh, sphere, origin);
        surface.basis.set(matrix).unwrap();
        surface.anchor = anchor;
        let center = face_local_center(surface.anchor.position, (origin, matrix));
        let [normal, _] = physics_planes(&triangle);
        let (initial, reversed) = face_gap(center, triangle.vertices[0], normal, 2.);
        assert!(!reversed);
        assert_eq!(initial, 2.020508848130703);
        let time = face_collision_root(clock, &surface, &triangle, None, None).unwrap();
        assert_eq!(time, 137.33425371242384);
        assert_eq!(clock.queued_time(time), 137.33425371244084);
    }

    #[test]
    fn static_face_secant_preserves_the_native_queue_rounding_boundary() {
        // A rolling stone first diverged here. One binary64 step later the
        // relative time is exactly halfway between consecutive queue slots.
        let triangle = Triangle {
            vertices: [
                [1.52587890625e-5, 1.8000047206878662, 352.500732421875],
                [-2.4999847412109375, 2.500004529953003, 347.500732421875],
                [-2.4999847412109375, 2.500004529953003, 352.500732421875],
            ],
            feature: 0,
        };
        let origin = [-724.1620483398438, -161.68719482421875, 514.96728515625];
        let matrix = [
            [-0.999999999999996, -1.5257377232998089e-9, 8.740945863370417e-8],
            [-7.619396424922283e-9, 0.9975640504874093, -0.06975647048950803],
            [-8.70901035270795e-8, -0.06975647048950842, -0.9975640504874053],
        ];
        let anchor = LinearAnchor {
            time: 143.77273155748844,
            position: [-724.1542202667808, -182.36231320386898, 163.5361811727594],
            velocity: [0.39978588, -0.5061948, -5.71546],
        };
        let start = anchor.time;
        let psi = 1. / 66.;
        let clock = SweepClock {
            time_seconds: start,
            last_psi_seconds: start,
            psi,
            next_psi_nominal: start + psi,
        };
        let world = sphere_on_mesh(&triangle, anchor.position, [0., -0.4, 0.]);
        let mesh = world.bodies.get(&1).unwrap();
        let sphere = world.bodies.get(&2).unwrap();
        let mut surface = StaticSurface::new(mesh, sphere, origin);
        surface.basis.set(matrix).unwrap();
        surface.anchor = anchor;
        let time = face_collision_root(clock, &surface, &triangle, None, None).unwrap();
        assert_eq!(time, 143.77429426152955);
        assert_eq!(((time - start) as f32).to_bits(), 0x3acc_d3a5);
    }

    #[test]
    fn fresh_static_face_overlap_waits_for_the_queued_impact() {
        let triangle = Triangle {
            vertices: [[-4., 0., -4.], [0., 0., 4.], [4., 0., -4.]],
            feature: 0,
        };
        let mut world = sphere_on_mesh(&triangle, [0., 1.99, 0.], [0., -0.4, 0.]);
        world.wake(2).unwrap();
        assert!(!world.body(2).unwrap().sleeping);
        let key = super::super::ContactKey {
            a: 1,
            b: 2,
            feature: 0,
            region: super::super::ContactRegion::Face,
        };
        assert!(world.detect_contacts(None, None, &[]).is_empty());
        let impact = world.detect_contacts(Some(key), None, &[]);
        assert!(impact.iter().any(|row| row.key == key));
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
                    sector_serial: 0,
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
        // A different triangle just fired at the shared queue timestamp.
        let before = world.clock.time_seconds;
        world.clock.time_seconds = SweepClock::from_world(&world).queued_time(crossing);
        assert_eq!(compare(&mut world), 0.);
        world.clock.time_seconds = before;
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
                        sector_serial: 0,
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

    #[test]
    fn normalized_4_and_edge_projection_and_plane_sample_are_bit_exact() {
        let mut seed = 0x7f4a_7c15_9e37_79b9_u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut next_f64 = || {
            let b = next();
            let exp = 1023 + ((b >> 58) as i32 - 32);
            f64::from_bits((b & 0x800f_ffff_ffff_ffff) | ((exp as u64) << 52))
        };
        for i in 0..30_000 {
            let v = if i % 7 == 0 {
                [0.0, -0.0, next_f64()]
            } else if i % 11 == 0 {
                [2.0, 0.0, 0.0]
            } else {
                [next_f64(), next_f64(), next_f64()]
            };
            let got = normalized(v, 4);
            let x = inverse_sqrt(squared(v), 4);
            let exp = v.map(|c| store_double(mul(load(c), x)));
            assert_eq!(got.map(f64::to_bits), exp.map(f64::to_bits), "v={v:?}");
        }
        let basis = super::super::math::rotation([0.2, -0.3, 0.4, (1.0 - 0.04 - 0.09 - 0.16_f64).sqrt()]);
        let identity = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        for case in 0..10_000 {
            let (edge, offset, mat) = if case < 16 {
                let s = if case & 1 == 0 { 1.0 } else { -1.0 };
                let z = if case & 2 == 0 { 0.0 } else { -0.0 };
                ([s * 2.5, z, z], [z, s * 1.25, z], identity)
            } else {
                (
                    [next_f64(), next_f64(), next_f64()],
                    [next_f64(), next_f64(), next_f64()],
                    basis,
                )
            };
            let radius = next_f64().abs().min(10.0);
            let inv_sq = store_double(div(load(1.), load(store_double(squared(edge)))));
            if let Some((g_fast, n_fast)) = edge_projection_fast(edge, offset, mat, radius, inv_sq)
            {
                let perp = cross_double(edge, offset);
                let dist_sq = store_double(mul(squared(perp), load(inv_sq)));
                let lot = transform(mat, cross_double(edge, perp));
                let inv_d = inverse_sqrt(load(dist_sq), 4);
                let factor = -mul(inv_d, load(inv_sq));
                let n_exp = lot.map(|v| f64::from(store_single(mul(load(v), factor))));
                let g_exp = store_single(sub(mul(load(dist_sq), inv_d), load(radius)));
                assert_eq!(g_fast.to_bits(), g_exp.to_bits());
                assert_eq!(n_fast.map(f64::to_bits), n_exp.map(f64::to_bits));
            } else if case < 16 {
                panic!("axis-aligned edge_projection_fast should succeed on case {case}");
            }
            let pos = [next_f64(), next_f64(), next_f64()];
            let plane = [next_f64(), next_f64(), next_f64()];
            let normal = normalized([next_f64(), next_f64(), next_f64()], 4);
            let got = plane_sample_certified(pos, plane, normal);
            let d = std::array::from_fn::<_, 3, _>(|i| sub(load(pos[i]), load(plane[i])));
            let exp = store_double(add(
                add(
                    mul(d[2], load(normal[2])),
                    mul(load(store_double(d[1])), load(normal[1])),
                ),
                mul(load(store_double(d[0])), load(normal[0])),
            ));
            assert_eq!(got.to_bits(), exp.to_bits());
        }
    }
}
